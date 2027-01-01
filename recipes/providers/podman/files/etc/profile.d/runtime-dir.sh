# The private directory of a user for sockets, where Podman keeps what runs at the moment.
# `xync-session` makes the same one for a desktop.
if [ -z "${XDG_RUNTIME_DIR:-}" ]; then
  xync_dir=/run/user/$(id -u)
  mkdir -m 0700 "$xync_dir" 2> /dev/null || :
  # Every user can write to /run/user, so somebody else may have made it.
  if [ ! -L "$xync_dir" ] &&
    [ "$(stat -c '%u %a %F' "$xync_dir" 2> /dev/null)" = "$(id -u) 700 directory" ]; then
    export XDG_RUNTIME_DIR="$xync_dir"
  fi
  unset xync_dir
fi
