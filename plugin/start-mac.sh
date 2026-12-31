#!/bin/sh
# Touch Portal starts the plugin through this script on macOS. A .tpp is a zip
# and may not preserve the executable bit, so it is restored here.
dir="$(cd "$(dirname "$0")" && pwd)"
bin="$dir/AppleMusicTP-mac"
if [ ! -f "$bin" ]; then
  echo "AppleMusicTP-mac is missing from $dir; this package has no macOS build." > "$dir/startup-error.txt"
  exit 1
fi
chmod +x "$bin" 2>/dev/null
exec "$bin" "$@"
