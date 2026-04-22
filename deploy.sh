#!/bin/bash
set -e

echo "=== Deploying tiny-dfr (macOS Touch Bar fork) ==="

echo "1. Stopping tiny-dfr service..."
sudo systemctl stop tiny-dfr

echo "2. Installing binary..."
sudo cp target/release/tiny-dfr /usr/bin/tiny-dfr

echo "3. Installing default config template..."
sudo cp share/tiny-dfr/config.toml /usr/share/tiny-dfr/config.toml

echo "4. Installing user config with macOS features..."
sudo cp etc-config-example.toml /etc/tiny-dfr/config.toml

echo "5. Starting tiny-dfr service..."
sudo systemctl start tiny-dfr

echo "6. Checking status..."
systemctl status tiny-dfr --no-pager | head -10

echo ""
echo "=== Deployment complete ==="
echo "Touch Bar should now show macOS-style layout:"
echo "  [esc] | [App Zone / Media Keys] | [< vol- vol+ bri- bri+]"
echo ""
echo "Features enabled:"
echo "  - macOS-style Esc key (left)"
echo "  - Control Strip (right) with chevron expand"
echo "  - App-specific keys for Firefox, Cursor, Alacritty"
echo "  - Now Playing (requires playerctl + active media)"
echo "  - Smooth animations on layer transitions"
