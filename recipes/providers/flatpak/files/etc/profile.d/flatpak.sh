# Show the programs of Flatpak in the launcher.
for xync_dir in /var/lib/flatpak "${XDG_DATA_HOME:-$HOME/.local/share}/flatpak"; do
  case ":${XDG_DATA_DIRS:=/usr/local/share:/usr/share}:" in
    *":$xync_dir/exports/share:"*) ;;
    *) XDG_DATA_DIRS="$xync_dir/exports/share:$XDG_DATA_DIRS" ;;
  esac
done
export XDG_DATA_DIRS

# Add Flathub once for each user, because users install programs only for themselves. Those who
# remove it with `flatpak remote-delete` do not get it again.
if [ ! -e "$xync_dir/.flathub-added" ] && [ "$(id -u)" -ge 1000 ]; then
  if flatpak remote-add --user --if-not-exists flathub \
    /usr/share/flatpak/flathub.flatpakrepo > /dev/null 2>&1; then
    : > "$xync_dir/.flathub-added"
  fi
fi
unset xync_dir
