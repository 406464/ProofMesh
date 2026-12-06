#!/bin/sh
set -eu
install_proofmesh() (
    [ "$(uname -s)" = Linux ] || { echo 'Use install.ps1 on Windows.' >&2; exit 1; }
    command -v python3 >/dev/null || { echo 'Python 3.11+ required.' >&2; exit 1; }
    python3 -c 'import sys; sys.exit(sys.version_info < (3,11))' || { echo 'Python 3.11+ required.' >&2; exit 1; }
    umask 077
    staging=$(mktemp -d)
    trap 'rm -r -- "$staging"' 0
    curl -fsS --output "$staging/client.pyz" '__ORIGIN__/client.pyz'
    python3 -I "$staging/client.pyz" install '__ORIGIN__' </dev/tty
)
install_proofmesh
