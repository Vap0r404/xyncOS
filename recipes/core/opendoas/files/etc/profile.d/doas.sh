# Only root can talk to dinit, so let doas restart and turn off the computer.
if [ "$(id -u)" != 0 ]; then
  alias reboot='doas reboot'
  alias poweroff='doas poweroff'
fi
