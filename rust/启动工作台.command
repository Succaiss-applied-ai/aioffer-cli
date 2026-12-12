#!/bin/zsh
set -eu
cd "${0:A:h}"
if ! command -v node >/dev/null && [[ -s "$HOME/.nvm/nvm.sh" ]]; then
  set +u
  source "$HOME/.nvm/nvm.sh"
  set -u
fi
./target/release/aioffer doctor
exec ./target/release/aioffer start
