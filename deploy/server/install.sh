#!/usr/bin/env bash
# Only for an already verified, extracted release bundle.
set -euo pipefail
base=$(cd "$(dirname "$0")" && pwd)
installer=$base/root/usr/local/sbin/gofro-core-install
case $#:${1:-} in
    2:*) exec "$installer" --install "$@" ;;
    1:--update) exec "$installer" --update ;;
    *) echo 'usage: install.sh IPv4 DNS_NAME | install.sh --update' >&2; exit 2 ;;
esac
