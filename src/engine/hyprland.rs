//! Bounded Hyprland IPC. No compositor access on the search/keystroke path.
use rustix::net::{self, AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
use serde::de::DeserializeOwned;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn socket_path() -> Option<PathBuf> {
    let instance = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?;
    if instance.is_empty() {
        return None;
    }
    Some(
        PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?)
            .join("hypr")
            .join(instance)
            .join(".socket.sock"),
    )
}

pub fn active() -> bool {
    std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some_and(|s| !s.is_empty())
}

fn request(path: &Path, message: &str, budget: Duration) -> Option<Vec<u8>> {
    let deadline = Instant::now() + budget;
    // Linux AF_UNIX connect can block on a full accept queue before read timeouts apply.
    let fd = net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )
    .ok()?;
    net::connect(&fd, &SocketAddrUnix::new(path).ok()?).ok()?;
    let mut stream = UnixStream::from(fd);
    stream.set_nonblocking(false).ok()?;
    stream.set_write_timeout(Some(budget)).ok()?;
    stream.write_all(message.as_bytes()).ok()?;
    let mut bytes = Vec::new();
    let mut buf = [0; 16384];
    while bytes.len() < 8 * 1024 * 1024 {
        stream
            .set_read_timeout(Some(deadline.checked_duration_since(Instant::now())?))
            .ok()?;
        let n = stream.read(&mut buf).ok()?;
        if n == 0 {
            return Some(bytes);
        }
        bytes.extend_from_slice(&buf[..n]);
    }
    None
}

fn ipc(message: &str) -> Option<Vec<u8>> {
    request(&socket_path()?, message, Duration::from_millis(60))
}

fn hyprctl(args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new("timeout")
        .args(["-k", "0.05s", "0.12s", "hyprctl"])
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

pub fn query<T: DeserializeOwned>(command: &str) -> Option<T> {
    if !active() {
        return None;
    }
    ipc(&format!("j/{command}"))
        .and_then(|data| serde_json::from_slice(&data).ok())
        .or_else(|| serde_json::from_slice(&hyprctl(&[command, "-j"])?).ok())
}

// Current Omarchy uses Lua dispatchers. Older compositors accept focuswindow etc.
fn dispatch(lua: &str, legacy: &str) -> bool {
    for command in [lua, legacy] {
        let reply =
            ipc(&format!("/dispatch {command}")).or_else(|| hyprctl(&["dispatch", command]));
        if reply.is_some_and(|bytes| bytes.trim_ascii() == b"ok") {
            return true;
        }
    }
    false
}

pub fn focus(address: &str, minimized: bool, floating: bool) -> bool {
    let restore_to = if minimized {
        let Some(workspace) = query::<serde_json::Value>("activeworkspace")
            .and_then(|w| w["id"].as_i64())
            .filter(|&id| id > 0)
        else {
            return false;
        };
        Some(workspace)
    } else {
        None
    };
    focus_with(address, restore_to, floating, dispatch)
}

fn focus_with(
    address: &str,
    restore_to: Option<i64>,
    floating: bool,
    mut send: impl FnMut(&str, &str) -> bool,
) -> bool {
    if !valid_address(address) {
        return false;
    }
    let target = format!(r#"window = "address:{address}""#);
    // Match the Omarchy dock: only pull windows out of its minimized workspace.
    if let Some(workspace) = restore_to
        && !send(
            &format!(r#"hl.dsp.window.move({{ workspace = "{workspace}", {target} }})"#),
            &format!("movetoworkspace {workspace},address:{address}"),
        )
    {
        return false;
    }
    if !send(
        &format!("hl.dsp.focus({{ {target} }})"),
        &format!("focuswindow address:{address}"),
    ) {
        return false;
    }
    if floating {
        send(
            &format!(r#"hl.dsp.window.alter_zorder({{ mode = "top", {target} }})"#),
            &format!("alterzorder top,address:{address}"),
        );
    }
    true
}

pub fn valid_address(s: &str) -> bool {
    s.strip_prefix("0x").is_some_and(|hex| {
        !hex.is_empty()
            && hex.len() <= 16
            && hex.bytes().all(|c| c.is_ascii_hexdigit())
            && hex.bytes().any(|c| c != b'0')
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn sends_validated_addresses_only_and_restores_before_focus() {
        let mut sent = Vec::new();
        let mut send = |lua: &str, legacy: &str| {
            sent.push((lua.to_owned(), legacy.to_owned()));
            true
        };
        assert!(!focus_with("0x1; exit", Some(1), true, &mut send));
        assert!(focus_with("0xab", Some(3), true, &mut send));
        assert_eq!(sent.len(), 3);
        assert_eq!(sent[0].1, "movetoworkspace 3,address:0xab");
        assert_eq!(sent[1].0, r#"hl.dsp.focus({ window = "address:0xab" })"#);
        assert_eq!(sent[1].1, "focuswindow address:0xab");
        assert_eq!(sent[2].1, "alterzorder top,address:0xab");
    }

    #[test]
    fn socket_reads_split_replies_and_times_out_on_stalled_peer() {
        let path = std::env::temp_dir().join(format!("spotlight-test-{}.sock", std::process::id()));
        let socket = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut client, _) = socket.accept().unwrap();
            let mut buf = [0; 9];
            client.read_exact(&mut buf).unwrap();
            assert_eq!(&buf, b"j/clients");
            client.write_all(b"[").unwrap();
            client.write_all(b"]").unwrap();
            drop(client);
            let (_stalled, _) = socket.accept().unwrap();
            std::thread::sleep(Duration::from_millis(150));
        });
        assert_eq!(
            request(&path, "j/clients", Duration::from_secs(1)).unwrap(),
            b"[]"
        );
        assert!(request(&path, "j/clients", Duration::from_millis(20)).is_none());
        server.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }
}
