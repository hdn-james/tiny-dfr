#!/bin/bash
set -e

echo "=== Deploying tiny-dfr (macOS Touch Bar fork) ==="

echo "1. Building release binary..."
cargo build --release

echo "2. Stopping tiny-dfr service..."
sudo systemctl stop tiny-dfr

echo "3. Installing binary..."
sudo cp target/release/tiny-dfr /usr/bin/tiny-dfr

echo "4. Installing default config template..."
sudo cp share/tiny-dfr/config.toml /usr/share/tiny-dfr/config.toml

echo "5. Installing SF Symbols font..."
if [ -f SFSymbolsFallback.otf ]; then
    sudo cp SFSymbolsFallback.otf /usr/share/tiny-dfr/SFSymbolsFallback.otf
    echo "    SF Symbols font installed."
else
    echo "    SFSymbolsFallback.otf not found, skipping (icons will fall back to SVG)."
fi

echo "6. Installing user config..."
sudo cp etc-config-example.toml /etc/tiny-dfr/config.toml

echo "7. Starting tiny-dfr service..."
sudo systemctl start tiny-dfr

echo "8. Checking status..."
systemctl status tiny-dfr --no-pager | head -10

echo ""
echo "=== Deployment complete ==="
echo "Touch Bar layout:"
echo "  Normal:   [Esc] | [App Zone] | [< Brightness Volume Mute]"
echo "  Expanded: [Esc] [Close] [Brightness] [Kbd backlight] [Mic/Search] [Media] [Volume]"
echo ""
echo "Features:"
echo "  - SF Symbol icons with dynamic volume/mute state"
echo "  - Control Strip with toggle sliders (brightness, volume)"
echo "  - Expanded mode with grouped buttons filling full bar width"
echo "  - Dynamic play/pause icon (MPRIS) and mute icon in expanded mode"
echo "  - 60fps slider rendering with debounced volume writes"
echo "  - App-specific keys for Firefox, Cursor, Alacritty"
echo "  - Smooth animations on layer transitions"
