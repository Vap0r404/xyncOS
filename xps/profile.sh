# What users put into ~/.local/bin comes first. `xps default` makes scripts there, to start a
# program from another source. Services and scripts of root do not read this file.
if [ "$(id -u)" -ge 1000 ]; then
  case "$PATH:" in
    "$HOME/.local/bin:"*) ;;
    *) export PATH="$HOME/.local/bin:$PATH" ;;
  esac
fi
