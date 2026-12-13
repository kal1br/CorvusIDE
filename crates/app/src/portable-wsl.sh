# Parameters are literal Windows paths and content-addressed directory names.
set -eu
base="$HOME/.local/share/CorvusIDE/tools"
mkdir -p "$base"
src=$(wslpath -u "$1")
shift
paths=
for tool in go gopls php phpactor opencode python; do
    key=$1
    shift
    dest="$base/$key"
    if [ ! -d "$dest" ]; then
        (
            flock 9
            [ ! -d "$dest" ] || exit 0
            temp=$(mktemp -d "$base/.install-XXXXXXXX")
            trap 'rm -rf "$temp"' EXIT
            tar -xzf "$src/$key/linux.tar.gz" -C "$temp"
            case "$tool" in
                phpactor)
                    printf '%s\n' '#!/bin/sh' 'exec php "$(dirname "$0")/phpactor.phar" "$@"' > "$temp/phpactor"
                    chmod +x "$temp/phpactor" ;;
                gopls|opencode|php) chmod +x "$temp/$tool" ;;
            esac
            mv -T "$temp" "$dest"
        ) 9>"$base/.lock"
    fi
    case "$tool" in
        go) export GOROOT="$dest/go"; paths="$paths$GOROOT/bin:" ;;
        python) paths="$paths$dest/python/bin:" ;;
        *) paths="$paths$dest:" ;;
    esac
done
export PATH="$paths$PATH"
if [ "$#" -eq 0 ]; then exec "${SHELL:-/bin/sh}" -i; fi
exec "$@"
