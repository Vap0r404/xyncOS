# The programs that the owner of Nix installed with `nix profile install`. They come last, so
# the programs of xyncOS start if there are two with the same name.
if [ -w /nix ] && [ "$(id -u)" != 0 ]; then
  case ":$PATH:" in
    *":$HOME/.nix-profile/bin:"*) ;;
    *) export PATH="$PATH:$HOME/.nix-profile/bin" ;;
  esac
  case ":${XDG_DATA_DIRS:=/usr/local/share:/usr/share}:" in
    *":$HOME/.nix-profile/share:"*) ;;
    *) XDG_DATA_DIRS="$XDG_DATA_DIRS:$HOME/.nix-profile/share" ;;
  esac
  export XDG_DATA_DIRS
  # Programs of Nix do not know where the certificates of this system are.
  export NIX_SSL_CERT_FILE="${NIX_SSL_CERT_FILE:-/etc/ssl/certs/ca-certificates.crt}"
fi
