#!/bin/bash
# Fetches the newest Linux x86_64 pahkat CLI on the dev channel to
# <dir>/bin/pahkat, checked before it is kept as CI checks it (fetchCli in
# divvun-actions' util/pahkat.ts, checkRelease in util/hash.ts): the
# signature over the release's BLAKE3SUMS verifies against the CI key, its
# trusted comment names main/pahkat at that version, and the box has the
# BLAKE3 hash BLAKE3SUMS lists for its file name.
set -euo pipefail

dir=$1
server=${PAHKAT_SERVER:-https://pahkat-3.giellalt.org/}
key=${PAHKAT_CI_KEY:-RWQkp7YVzweZBSfw15ZgnFk5JC2XL7RpuRMf+Py/i+THc1JMVpUzBR3r}
name=main/pahkat

fail() {
    echo "fetch-pahkat: $*" >&2
    exit 1
}

urldecode() {
    printf '%b' "$(printf '%s' "$1" | sed 's/%\([0-9A-Fa-f][0-9A-Fa-f]\)/\\x\1/g')"
}

# The value of field $1 in trusted comment $2, read as divvun-actions'
# commentFields reads it: `name "value"` or `name value` pairs joined by
# ", ". A comment of any other form has no fields.
comment_field() {
    local wanted=$1 rest=$2 value=
    local re='^([a-z]+) ("([^"\\]*)"|([^[:space:]",]+))(, |$)'
    while [ -n "$rest" ]; do
        [[ $rest =~ $re ]] || return 0
        if [ "${BASH_REMATCH[1]}" = "$wanted" ]; then
            value=${BASH_REMATCH[3]}${BASH_REMATCH[4]}
        fi
        rest=${rest:${#BASH_REMATCH[0]}}
    done
    printf '%s' "$value"
}

latest="${server%/}/v1/download/$name/latest?os=linux&arch=x86_64&channel=dev"
answer=$(curl -sS -o /dev/null -w '%{http_code} %{redirect_url}' "$latest")
status=${answer%% *}
link=${answer#* }
if [ "$status" != 303 ] || [ -z "$link" ]; then
    fail "$server offers no $name for linux on x86_64 (it answered $status)"
fi

release=${link%/*}
file=$(urldecode "${link##*/}")
version=$(urldecode "${release##*/}")

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
curl -fsSL -o "$work/BLAKE3SUMS" "$release/BLAKE3SUMS"
curl -fsSL -o "$work/BLAKE3SUMS.minisig" "$release/BLAKE3SUMS.minisig"
curl -fsSL -o "$work/pahkat.pkt.box" "$link"

if ! comment=$(minisign -V -Q -P "$key" -m "$work/BLAKE3SUMS" -x "$work/BLAKE3SUMS.minisig"); then
    fail "the signature over $name $version's BLAKE3SUMS does not verify against the CI key"
fi
signed_package=$(comment_field package "$comment")
signed_version=$(comment_field version "$comment")
if [ "$signed_package" != "$name" ] || [ "$signed_version" != "$version" ]; then
    fail "$name $version's BLAKE3SUMS is signed for $signed_package $signed_version"
fi

listed=
while IFS= read -r line; do
    if [[ $line =~ ^[0-9a-f]{64}\ \ (.+)$ ]] && [ "${BASH_REMATCH[1]}" = "$file" ]; then
        listed=${line:0:64}
        break
    fi
done < "$work/BLAKE3SUMS"
hash=$(b3sum --no-names "$work/pahkat.pkt.box")
if [ -z "$listed" ] || [ "$hash" != "$listed" ]; then
    fail "$file of $name $version is not the file its BLAKE3SUMS lists"
fi

box extract --quiet -o "$work/root" "$work/pahkat.pkt.box"
install -D -m 0755 "$work/root/bin/pahkat" "$dir/bin/pahkat"
cli=$("$dir/bin/pahkat" --version)
echo "fetch-pahkat: $cli, $name $version"
