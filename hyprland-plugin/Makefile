CXX := g++
CXXFLAGS := -shared -fPIC -fno-gnu-unique -O3 -std=c++23 -Wall -Wextra -Wno-unused-parameter -DWLR_USE_UNSTABLE $(shell pkg-config --cflags hyprland)
LDFLAGS := -lGLESv2

TARGET := libspotlight_glass.so
INSTALL_DIR := $(HOME)/.local/lib/spotlight

all: $(TARGET)

$(TARGET): spotlight_glass.cpp
	$(CXX) $(CXXFLAGS) -o $@ $< $(LDFLAGS)

install: $(TARGET)
	install -Dm755 $(TARGET) $(INSTALL_DIR)/$(TARGET)

clean:
	rm -f $(TARGET)

.PHONY: all install clean
