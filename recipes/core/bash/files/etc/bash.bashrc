# Settings of interactive Bash shells for all users. Your own go to ~/.bashrc.

if [ -r /etc/shrc ]; then
  # shellcheck source=recipes/core/xync-filesystem/files/etc/shrc
  . /etc/shrc
fi
shopt -s checkwinsize histappend
HISTCONTROL=ignoreboth
if [ -z "${BASH_COMPLETION_VERSINFO:-}" ] && [ -r /usr/share/bash-completion/bash_completion ]; then
  # shellcheck source=/dev/null  # Belongs to the package bash-completion.
  . /usr/share/bash-completion/bash_completion
fi
