#!/bin/bash
# Fetches the newest Linux x86_64 pahkat CLI on the dev channel to
# <dir>/bin/pahkat, checked before it is kept as CI checks it (fetchCli in
# divvun-actions' util/pahkat.ts, checkRelease in util/hash.ts): both halves
# of the signature over the release's BLAKE3SUMS, minisign Ed25519 and
# ML-DSA-87, verify against the CI key pair, its trusted comment names
# main/pahkat at that version, and the box has the BLAKE3 hash BLAKE3SUMS
# lists for its file name.
#
# The keys are PAHKAT_CI_KEY and PAHKAT_CI_ML_DSA_KEY of util/pahkat.ts, which
# change here when they change there. Needs OpenSSL 3.5 or newer for ML-DSA.
set -euo pipefail

dir=$1
server=${PAHKAT_SERVER:-https://pahkat-3.giellalt.org/}
key=${PAHKAT_CI_KEY:-RWSx3gEFCowoe0vISzJJ0bEMc+4eQJuYzv02FWCzHtimyiMkJHdDeIwJ}
ml_dsa_key=${PAHKAT_CI_ML_DSA_KEY:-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}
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

# The trusted comment of the six-line hybrid signature $3 over $2, a document
# of the kind $1 names, when both of its halves verify against the CI key
# pair, as divvun-actions' verifyHybridSignature reads it. The ML-DSA half
# signs the kind and the trusted comment along with the document.
verify_hybrid_signature() {
    local label=$1 document=$2 signature=$3 dir comment
    local -a lines
    dir=$(mktemp -d "$work/verify.XXXXXX") || return 1

    mapfile -t lines < "$signature" || return 1
    if [ "${#lines[@]}" != 6 ]; then
        echo "the signature has ${#lines[@]} lines, not six" >&2
        return 1
    fi
    if [[ ${lines[4]} != "untrusted comment:"* ]]; then
        echo "the signature's fifth line is not an untrusted comment" >&2
        return 1
    fi

    printf '%s' "${lines[5]}" | base64 -d > "$dir/ml-dsa.sig" || return 1
    if [ "$(wc -c < "$dir/ml-dsa.sig")" -ne 4627 ]; then
        echo "the signature's sixth line is not an ML-DSA-87 signature" >&2
        return 1
    fi
    # What comes before the raw key in a SubjectPublicKeyInfo of ML-DSA-87.
    printf '\x30\x82\x0a\x32\x30\x0b\x06\x09\x60\x86\x48\x01\x65\x03\x04\x03\x13\x03\x82\x0a\x21\x00' \
        > "$dir/ml-dsa.der" || return 1
    printf '%s' "$ml_dsa_key" | base64 -d >> "$dir/ml-dsa.der" || return 1

    printf '%s\n' "${lines[@]:0:4}" > "$dir/minisig" || return 1
    comment=$(minisign -V -Q -P "$key" -m "$document" -x "$dir/minisig") || return 1

    { printf '%s\n%s\n' "$label" "$comment" && cat "$document"; } > "$dir/message" || return 1
    openssl pkeyutl -verify -pubin -keyform DER -inkey "$dir/ml-dsa.der" \
        -rawin -in "$dir/message" -sigfile "$dir/ml-dsa.sig" >&2 || return 1

    printf '%s' "$comment"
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

if ! comment=$(verify_hybrid_signature "pahkat attestation v1" "$work/BLAKE3SUMS" "$work/BLAKE3SUMS.minisig"); then
    fail "the signature over $name $version's BLAKE3SUMS does not verify against the CI key pair"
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
