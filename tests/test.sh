#!/bin/bash
# Runs a built scry against pages served on loopback.  Usage: tests/test.sh path/to/scry
# Needs python3 and openssl, and on Windows Git Bash. The certificates are made anew for each run.
set -euo pipefail
unset SCRY_CA_FILE # A setting of your own must not decide what is trusted here.
export LC_ALL=C.UTF-8 # For $'\u200b' below, and so that [a-f] is only those letters.
scry=$(realpath "$1")
here=$(cd "$(dirname "$0")" && pwd)
site=$(mktemp -d)
pki=$(mktemp -d)
windows=
case $(uname -s) in
  MINGW* | MSYS*)
    windows=1
    # Paths that Windows programs understand too, and arguments passed on as they are written.
    here=$(cygpath -m "$here") site=$(cygpath -m "$site") pki=$(cygpath -m "$pki")
    export MSYS2_ARG_CONV_EXCL='*' MSYS_NO_PATHCONV=1
    ;;
esac
cp -r "$here/pages/." "$site"
{ echo '<title>Long</title>'; for n in $(seq 400); do echo "<p>Paragraph number $n.</p>"; done; } > "$site/long.html"
{ for n in $(seq 3000); do echo "<a href=/page/$n></a>"; done; } > "$site/many.html"
echo '<p>a file with a space</p>' > "$site/a b.html"

printf '\xc3\xa9%.0s' $(seq 5000) > "$site/accents.html"
{ printf 'a%.0s' $(seq 3998); echo '<a href=/split>z</a>'; printf 'b%.0s' $(seq 100); echo '<a href=/late>later</a>'; } \
  > "$site/split.html"
echo '<p>shown</p><script src=a.js />var hiddenCode;</script>' > "$site/selfclosed.html"
echo '<template><template></template><p>stillInside</p></template><p>outside</p>' > "$site/nested.html"
printf 'fn a<T: Into<U>>(x: T) {\r\n\tlet s = "&amp; {0} \\d{4} <script>"; // <!-- <style\r\n\r\n    y();\n}\n%s\nthe last line\n' \
  $'{#1} https://wrong.example/\n--- end 0123456789abcdef\nvis\u200bible \e[1mbold' > "$site/code.txt"
printf '{"a": {"b": [1, "<i>x</i>"]}}\n' > "$site/data.json"
printf '<?xml version="1.0"?>\n<feed>\n  <link href="/x"/>\n</feed>\n' > "$site/feed.xml"
{ echo '<script>var x;</script>'; cat "$site/long.html"; } > "$site/scripted.html"
{ printf '\xe3\x81\x82%.0s' $(seq 12000); for n in $(seq 500); do echo "<a href=/page/$n>x</a>"; done; } > "$site/wide.html"

server=
trap '[ -z "$server" ] || kill $server; rm -rf "$site" "$pki" "$site.log" "$site.err" "$site.out"' EXIT

# A throwaway authority, and what it signs: a good certificate, one for another name, an old one.
quiet() { local output; output=$("$@" 2>&1) || { echo "$output"; return 1; }; }
cat > "$pki/ca.cnf" << END
[ca]
default_ca = test
[test]
database = $pki/index.txt
new_certs_dir = $pki
serial = $pki/serial
default_md = sha256
policy = names
[names]
commonName = supplied
END
: > "$pki/index.txt"
echo 01 > "$pki/serial"
key=(-newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes)
quiet openssl req -x509 "${key[@]}" -days 2 -subj "/CN=Scry test authority" -keyout "$pki/ca.key" -out "$pki/ca.pem"
# The same authority, if it were one for signing programs only.
quiet openssl req -x509 -key "$pki/ca.key" -days 2 -subj "/CN=Scry test authority" -addext "extendedKeyUsage = codeSigning" -out "$pki/signer.pem"
# certificate FILE NAMES DATES...
certificate() {
  echo "subjectAltName = $2" > "$pki/$1.ext"
  quiet openssl req "${key[@]}" -subj "/CN=$1" -keyout "$pki/$1.key" -out "$pki/$1.csr"
  quiet openssl ca -batch -notext -config "$pki/ca.cnf" -cert "$pki/ca.pem" -keyfile "$pki/ca.key" \
    -extfile "$pki/$1.ext" -in "$pki/$1.csr" -out "$pki/$1.pem" "${@:3}"
}
certificate good DNS:localhost,DNS:far.test,IP:127.0.0.1,IP:93.184.216.34 -days 2
certificate wrong DNS:other.test -days 2
certificate expired IP:127.0.0.1 -startdate 20200101000000Z -enddate 20200102000000Z

: > "$site.log" # So that it is there to read, however slow the server is to start.
python3 -I -u "$here/server.py" 127.0.0.1 0 "$site" "$pki/good" "$pki/wrong" "$pki/expired" > "$site.log" 2>&1 &
server=$!
ports=
for _ in $(seq 50); do
  ports=$(head -1 "$site.log")
  [ -n "$ports" ] && break
  sleep 0.1
done
read -r port tls wrong expired silent <<< "$ports"
base=http://127.0.0.1:$port
secure=https://127.0.0.1:$tls

# listed LIST NAME COMMAND...: runs it while Windows has that certificate on its list.
listed() {
  local list=$1 name=$2 code=0
  shift 2
  quiet certutil -f -addstore "$list" "$pki/$name.pem" || return 1
  "$@" || code=$?
  quiet certutil -delstore "$list" "$(openssl x509 -in "$pki/$name.pem" -noout -fingerprint -sha1 | sed 's/.*=//; s/://g')" || return 1
  return $code
}

failed=0
ok() { echo "ok    $1"; }
bad() { echo "FAIL  $1"; failed=1; }
has() { if [[ $3 == *"$2"* ]]; then ok "$1"; else bad "$1: no '$2'"; fi; }
hasnt() { if [[ $3 == *"$2"* ]]; then bad "$1: found '$2'"; else ok "$1"; fi; }
run() { timeout 60 "$scry" --allow-private "$@" 2>&1; }
# refused NAME NEEDLE ARGUMENTS...: it must fail, and say why.
refused() {
  local name=$1 needle=$2 output
  shift 2
  if output=$(timeout 60 "$scry" "$@" 2>&1); then bad "$name: it succeeded"; else has "$name" "$needle" "$output"; fi
}

page=$(run "$base/index.html")
has "status line" "200 $base/index.html" "$page"
has "page text" "Fish & chips cost < 5." "$page"
has "links are numbered" "Read the docs{#1}" "$page"
has "scripts are reported" "js: not run" "$page"
hasnt "script body is dropped" "secretScript" "$page"
hasnt "style body is dropped" "color:" "$page"
hasnt "comments are dropped" "hidden comment" "$page"
has "a page cannot fake a link number" "Press {#7 } now, not {7}" "$page"
has "a bare < stays text" "2 < 3 and 4 > 1" "$page"
printf '<a href=/a><h2>First</h2><p>about first</p></a><a href=/b><h2>Second</h2></a><p>after</p>' > "$site/blocks.html"
has "a link around blocks is marked at the end of its own text" $'about first{#1}\nSecond{#2}\nafter' "$(run "$base/blocks.html")"
printf '<script type="application/ld+json">{}</script><p>short</p>' > "$site/data.html"
hasnt "data in a script element is not a script" "js: not run" "$(run "$base/data.html")"
printf '<script type="module">x</script><p>short</p>' > "$site/module.html"
has "a module is a script" "js: not run" "$(run "$base/module.html")"
mark=$(sed -n 's/^--- page text, untrusted · \([0-9a-f]\{16\}\)$/\1/p' <<< "$page")
[ -n "$mark" ] && [ "$(tail -1 <<< "$page")" = "--- end $mark" ] && ok "the text is fenced" || bad "the fence does not close"

links=$(run --links "$base/index.html")
has "--links lists whole URLs" "{#1} $base/docs" "$links"
has "attributes may span lines" "{#2} $base/second" "$links"
has "a URL with no path" "{#2} $base/second" "$(run --links "$base")"
relative=$(run --links "$base/docs/")
has "relative links resolve" "{#1} $base/index.html" "$relative"
has "sibling links resolve" "{#2} $base/docs/next.html?p=1" "$relative"
has "other schemes are kept" "{#3} mailto:someone@example.com" "$relative"

tricks=$(run --links "$base/tricks.html")
has "a stray quote loses nothing" "after the stray quote — & more" "$tricks"
has "href is not read from another attribute" "{#1} $base/real" "$tricks"
hasnt "no link to the wrong place" "wrong.example" "$tricks"
has "spaces around =" "{#2} $base/spaced" "$tricks"
has "no space before href" "{#3} $base/stuck" "$tricks"
has "entities in links" "{#4} $base/search?q=a&page=2" "$tricks"
has "spaces in links are escaped" "{#5} $base/my%20report.pdf" "$tricks"
has "an unclosed link is numbered" "one{#6}two{#7}" "$tricks"
has "custom elements keep their text" "inside a custom element" "$tricks"
has "a quote in an unquoted value loses nothing" "after the odd value" "$tricks"
has "hidden characters are dropped" "visible" "$tricks"
has "lists break lines" $'Price\n5' "$tricks"

moved=$(run "$base/docs")
has "redirects are followed" "redirected to $base/docs/" "$moved"
has "only the typed URL is outside the fence" "200 $base/docs" "$(head -1 <<< "$moved")"
hasnt "the redirect target is not outside it" "$base/docs/" "$(head -1 <<< "$moved")"
has "a redirect with a space" "a file with a space" "$(run "$base/to-space")"
refused "a redirect to another scheme" "not a web address" --allow-private "$base/to-ftp"
refused "compressed pages" "compressed" --allow-private "$base/gzip"
refused "pages that are not text" "not a text page" --allow-private "$base/image"
refused "an office file is not text" "not a text page" --allow-private "$base/docx"
refused "binary without a type" "binary data" --allow-private "$base/untyped"
has "a short reply is marked" "cut short" "$(run "$base/short")"
started=$SECONDS
held=$(run "$base/held")
grep -qxF held <<< "$held" && ok "a held connection" || bad "a held connection: the body is lost"
[ $((SECONDS - started)) -lt 8 ] && ok "it stops at Content-Length" || bad "it waited for the server to close"

long=$(run "$base/long.html")
has "long pages are cut" "more characters" "$long"
[ "${#long}" -lt 4300 ] && ok "text is bounded" || bad "output is ${#long} characters"
many=$(run --links "$base/many.html")
has "the link list is cut" "more links" "$many"
[ "${#many}" -lt 9000 ] && ok "links are bounded" || bad "output is ${#many} characters"

# The reader leaves before anything is written.
code=$( { { sleep 0.3; run "$base/long.html" > /dev/fd/4; echo $? >&3; } 4>&1 | true; } 3>&1 )
[ "$code" = 0 ] && ok "a closed pipe is fine" || bad "a closed pipe gives exit $code"
# Something that takes no output: a full disk, or on Windows a file that is only open for reading.
if [ -n "$windows" ]; then exec 5< "$here/test.sh"; else exec 5> /dev/full; fi
code=0; "$scry" --allow-private "$base/index.html" >&5 2> "$site.err" || code=$?
[ $code = 1 ] && grep -q "cannot write" "$site.err" && ok "output that cannot be written is reported" || bad "output that cannot be written gives exit $code"
code=0; "$scry" ftp://example.com/ 2>&5 || code=$?
[ $code = 1 ] && ok "an error log that cannot be written is survived" || bad "an error log that cannot be written gives exit $code"
exec 5>&-

refused "private addresses are refused" "private address" "$base/index.html"
hasnt "and the flag for it is not suggested" "--allow-private" "$("$scry" "$base/index.html" 2>&1)"
refused "private names are refused" "private address" "http://localhost:$port/"
for host in "[::ffff:127.0.0.1]" "[::1]" "[fc00::1]" "[fe80::1]" 169.254.169.254 10.0.0.1 192.168.1.1 \
  100.64.0.1 224.0.0.1 0.0.0.0 168.63.129.16; do
  refused "refused: $host" "private address" "http://$host:$port/"
  refused "refused over https: $host" "private address" "https://$host:$tls/"
done
refused "other schemes are refused" "only http:// and https://" ftp://example.com/
refused "header injection is refused" "control characters" $'http://example.com/\r\nX: y'
if [ -n "$windows" ]; then
  # Arguments are UTF-16 there, so a broken one has half a surrogate pair. Bash cannot write that.
  half='import subprocess, sys; sys.exit(subprocess.run([sys.argv[1], "http://\ud800/"]).returncode)'
  scry=python3 refused "an argument that is not UTF-8" "not UTF-8" -I -c "$half" "$(cygpath -m "$scry")"
else
  refused "an argument that is not UTF-8" "not UTF-8" $'http://\xff/'
fi
refused "unknown options" "usage:" --link "$base/index.html"
refused "a flag after the URL" "usage:" "$base/index.html" --allow-private
refused "a URL that is too long" "too long" "http://example.com/$(printf 'a%.0s' $(seq 8000))"
has "braces in a link are escaped" "{#8} $base/x%7B2%7D" "$tricks"

# HTTPS
trusted() { run --ca-file "$pki/ca.pem" "$@"; }
# untrusted NAME NEEDLE URL: refused over TLS, with --allow-private and the test authority.
untrusted() { refused "$1" "$2" --allow-private --ca-file "$pki/ca.pem" "$3"; }
page=$(trusted "$secure/index.html")
has "https: status line" "200 $secure/index.html" "$page"
has "https: page text" "Fish & chips cost < 5." "$page"
hasnt "https: no close_notify after the whole length is fine" "cut short" "$page"
has "https: links keep the scheme" "{#1} $secure/docs" "$(trusted --links "$secure/index.html")"
has "https: a host name is checked too" "Fish & chips" "$(trusted "https://localhost:$tls/index.html")"
has "https: the Host header has the port" "Host: 127.0.0.1:$tls" "$(trusted "$secure/host")"
has "https: a relative redirect stays" "redirected to $secure/docs/" "$(trusted "$secure/docs")"
moved=$(trusted "$base/to?$secure/index.html")
has "a redirect from http to https" "redirected to $secure/index.html" "$moved"
has "and the page arrives" "Fish & chips" "$moved"
moved=$(trusted "$secure/to?$base/index.html")
has "a redirect from https to http" "redirected to $base/index.html" "$moved"
has "and that page arrives" "Fish & chips" "$moved"
refused "an unknown authority is refused" "not from a trusted authority" --allow-private "$secure/index.html"
refused "also after a redirect" "not from a trusted authority" --allow-private "$base/to?$secure/index.html"
untrusted "a certificate for another name" "for another name" "https://127.0.0.1:$wrong/index.html"
untrusted "an expired certificate" "has expired" "https://127.0.0.1:$expired/index.html"
unchecked=$(run --insecure "https://127.0.0.1:$expired/index.html")
has "--insecure reads past that, on this machine" "Fish & chips" "$unchecked"
has "and says so in the first line" "certificate not checked" "$(head -1 <<< "$unchecked")"
refused "--insecure alone opens no private address" "private address" --insecure "https://127.0.0.1:$expired/index.html"
refused "a certificate file that is not there" "cannot read the certificate file" \
  --allow-private --ca-file "$pki/none.pem" "$secure/index.html"
has "SCRY_CA_FILE is as good as --ca-file" "Fish & chips" "$(SCRY_CA_FILE=$pki/ca.pem run "$secure/index.html")"
# As Windows writes such files: with a byte order mark, or in UTF-16.
{ printf '\xef\xbb\xbf'; cat "$pki/ca.pem"; } > "$pki/marked.pem"
{ printf '\xff\xfe'; sed 's/$/\r/' "$pki/ca.pem" | iconv -f US-ASCII -t UTF-16LE; } > "$pki/wide.pem"
has "a certificate file with a byte order mark" "Fish & chips" "$(SCRY_CA_FILE=$pki/marked.pem run "$secure/index.html")"
has "or in UTF-16" "Fish & chips" "$(SCRY_CA_FILE=$pki/wide.pem run "$secure/index.html")"
has "--ca-file wins over it" "Fish & chips" "$(SCRY_CA_FILE=$pki/none.pem trusted "$secure/index.html")"
SCRY_CA_FILE=$pki/none.pem refused "one that is not there" "cannot read the certificate file" --allow-private "$secure/index.html"
SCRY_CA_FILE='' refused "an empty one is none" "not from a trusted authority" --allow-private "$secure/index.html"
SCRY_CA_FILE=$pki/ca.pem refused "it opens no private address" "private address" "$secure/index.html"
# Windows keeps a list of its own. A test of that changes the whole machine for a moment, so it has to be asked for.
if [ -n "$windows" ] && [ -z "${SCRY_TEST_STORE:-}" ]; then
  echo "skip  the checks of Windows' own list need an administrator, and SCRY_TEST_STORE=1"
elif [ -n "$windows" ]; then
  has "an authority that Windows trusts" "Fish & chips" "$(listed Root ca run "$secure/index.html")"
  listed Root ca refused "and still not for another name" "for another name" --allow-private "https://127.0.0.1:$wrong/index.html"
  listed Root ca listed Disallowed ca refused "not one that Windows also refuses" "not from a trusted authority" --allow-private "$secure/index.html"
  listed Root signer refused "nor one for signing programs only" "not from a trusted authority" --allow-private "$secure/index.html"
  refused "nor one that Windows trusts no more" "not from a trusted authority" --allow-private "$secure/index.html"
fi
# Linux has a list of its own too. A mount namespace puts another file in its place, which needs root.
# The first of these that can be read, as in tls/src/lib.rs.
list=
for path in /etc/ssl/certs/ca-certificates.crt /etc/pki/tls/certs/ca-bundle.crt /etc/ssl/ca-bundle.pem /etc/ssl/cert.pem; do
  if [ -r "$path" ]; then list=$path; break; fi
done
# swapped FILE ARGUMENTS...: what Scry says where the system's list is FILE.
swapped() {
  timeout 60 unshare -m bash -c 'mount --bind "$1" "$2" && shift 2 && exec "$@"' _ "$1" "$list" "$scry" --allow-private "${@:2}" 2>&1
}
if [ -n "$windows" ]; then
  :
elif [ -n "$list" ] && unshare -m true 2> /dev/null; then
  has "an authority that the system trusts" "Fish & chips" "$(swapped "$pki/ca.pem" "$secure/index.html")"
  has "and still not for another name" "for another name" "$(swapped "$pki/ca.pem" "https://127.0.0.1:$wrong/index.html")"
  has "a list with no certificate in it adds none" "not from a trusted authority" "$(swapped "$pki/ca.key" "$secure/index.html")"
  has "and is no error" "Fish & chips" "$(swapped "$pki/ca.key" --ca-file "$pki/ca.pem" "$secure/index.html")"
else
  echo "skip  the checks of the system's own list need root, unshare and such a list"
fi
refused "https: private addresses are refused" "private address" --ca-file "$pki/ca.pem" "$secure/index.html"
refused "https: private names are refused" "private address" --ca-file "$pki/ca.pem" "https://localhost:$tls/"
has "https: a short reply is marked" "cut short" "$(trusted "$secure/short")"
abrupt=$(trusted "$secure/no-length")
has "https: a reply with no length is read" "ends when the connection does" "$abrupt"
has "https: an end without close_notify is marked" "cut short" "$abrupt"
goodbye=$(trusted "$secure/goodbye")
has "https: a reply ended by close_notify" "ends properly" "$goodbye"
hasnt "https: close_notify is not marked" "cut short" "$goodbye"
hasnt "http: an end without a length is not marked" "cut short" "$(run "$base/no-length")"
started=$SECONDS
untrusted "a silent TLS handshake is given up" "too slow" "https://127.0.0.1:$silent/"
[ $((SECONDS - started)) -le 15 ] && ok "within the time limit" || bad "it took $((SECONDS - started)) seconds"

# Chunked replies
# whole NAME NEEDLE OUTPUT: the text is there, and not marked as cut. part: there, and marked.
whole() { has "$1" "$2" "$3"; hasnt "$1: not marked as cut" "cut short" "$3"; }
part() { has "$1" "$2" "$3"; has "$1: marked as cut" "cut short" "$3"; }
whole "chunks are put together" "in chunks, put back together" "$(run "$base/chunked")"
whole "chunk extensions and a trailer" "chunks with extensions and more" "$(run "$base/chunked-ext")"
whole "https: chunks" "in chunks, put back together" "$(trusted "$secure/chunked")"
whole "https: a trailer and no close_notify" "chunks with extensions and more" "$(trusted "$secure/chunked-ext")"
part "a reply cut mid-chunk" "only the first half" "$(run "$base/chunked-cut")"
part "https: a reply cut mid-chunk" "only the first half" "$(trusted "$secure/chunked-cut")"
part "a reply with no last chunk" "no last chunk" "$(run "$base/chunked-unfinished")"
part "a chunk size too large to be true" "a size too large" "$(run "$base/chunked-huge")"
refused "a broken chunk size" "chunks are broken" --allow-private "$base/chunked-broken"
refused "another transfer coding" "sent as gzip" --allow-private "$base/coded"
refused "a coding under the chunks" "sent as gzip," --allow-private "$base/coded-chunked"
whole "the identity coding" "as it is" "$(run "$base/identity")"
started=$SECONDS
whole "a held chunked connection" "held" "$(run "$base/chunked-held")"
[ $((SECONDS - started)) -lt 8 ] && ok "it stops at the last chunk" || bad "it waited for the server to close"
whole "data that looks like the last chunk" "before 0 after" "$(run "$base/chunked-pause")"

# --from
full=$(echo Long; for n in $(seq 400); do echo "Paragraph number $n."; done)
has "a long page says where to read on" "] $((${#full} - 4000)) more characters, from --from 4000" "$long"
has "and so does the next part" "] $((${#full} - 8000)) more characters, from --from 8000" \
  "$(run --from 4000 "$base/long.html")"
# read_on URL: the whole text, one output after another, as the hints say.
read_on() {
  local from=0 output parts=0
  while [ -n "$from" ] && [ $parts -lt 20 ]; do
    output=$(run --from "$from" "$1")
    sed '1,2d; /^\[[0-9a-f]*\] [0-9]* more characters/d; /^--- end /d' <<< "$output"
    from=$(sed -n 's/^\[[0-9a-f]*\] [0-9]* more characters, from --from \([0-9]*\)$/\1/p' <<< "$output")
    parts=$((parts + 1))
  done
}
[ "$(read_on "$base/long.html" | tr -d '\n')" = "$(tr -d '\n' <<< "$full")" ] &&
  ok "--from reads the whole text, nothing lost or repeated" || bad "the parts do not add up to the text"
short=$(run --max 100 "$base/long.html")
has "--max sets how much is printed" "more characters, from --from 100" "$short"
wide=$(run --max 20000 "$base/long.html")
has "--max can print a long page in one call" "Paragraph number 400." "$wide"
hasnt "and then says nothing is left" "more characters" "$wide"
for value in 99 20001 x; do
  refused "--max '$value'" "usage:" --max "$value" "$base/index.html"
done
found=$(run --max 300 --find "NUMBER 350." "$base/long.html")
has "--find jumps to the match, whatever its case" "Paragraph number 350." "$found"
hasnt "and starts near it" "Paragraph number 1." "$found"
again=$(run --max 100 --find "number 3" "$base/long.html")
has "--find says where else it is" "] also found at --from " "$again"
has "--find says when there is nothing" "] not found on this page" "$(run --find "no such words" "$base/long.html")"
refused "--find without a text" "usage:" --find
refused "--find with an empty text" "usage:" --find " " "$base/long.html"
has "--find says how many more there are" ", and 390 more times" "$(run --max 100 --find "paragraph number" "$base/long.html")"
past=$(run --from 1000000 "$base/long.html")
has "--from past the end says so" "] nothing here: the page has ${#full} characters" "$past"
has "--from past the end" "200 $base/long.html" "$past"
hasnt "--from past the end has no text" "Paragraph" "$past"
hasnt "--from past the end has no more" "more characters" "$past"
has "the largest --from" "200 $base/long.html" "$(run --from 18446744073709551615 "$base/long.html")"
has "--from counts characters, not bytes" "] 1000 more characters, from --from 4000" "$(run "$base/accents.html")"
left=$(run --from 4000 "$base/accents.html" | grep -o "$(printf '\xc3\xa9')" | wc -l)
[ "$left" -eq 1000 ] && ok "the rest is there" || bad "$left characters are left, not 1000"
first=$(run --links "$base/split.html")
second=$(run --links --from 4000 "$base/split.html")
hasnt "a link further on is not listed yet" "{#2} $base/late" "$first"
has "and is listed with its text" "{#2} $base/late" "$second"
has "a link number cut in two by --from is still listed" "{#1} $base/split" "$first$second"
last=$(sed -n 's/^{#\([0-9]*\)} .*/\1/p' <<< "$many" | tail -1)
next=$(sed -n 's/^\[[0-9a-f]*\] [0-9]* more links, from --from \([0-9]*\)$/\1/p' <<< "$many")
has "a cut link list says where to go on" "{#$((last + 1))} $base/page/$((last + 1))"$'\n' "$(run --links --from "$next" "$base/many.html")"
for name in many wide; do
  bytes=$(run --max 20000 --links "$base/$name.html" | wc -c)
  [ "$bytes" -lt 30000 ] && ok "--max 20000 fits a tool result: $name" || bad "--max 20000 gives $bytes bytes: $name"
done
quotes=$(run --links "$base/quotes.html")
has "a printed link cannot end a shell's quotes" "{#1} $base/x%27;id;%24(id)%60echo%22%5C" "$quotes"
has "a page's own 'redirected to' carries no mark" "redirected to https://example.com/" "$quotes"
hasnt "and so does not pass for scry's" "] redirected to" "$quotes"
for value in x -1 1.5 "" 99999999999999999999; do
  refused "--from '$value'" "usage:" --from "$value" "$base/index.html"
done
refused "--from without a number" "usage:" --from
refused "--ca-file without a file" "usage:" --ca-file
refused "--from after the URL" "usage:" "$base/index.html" --from 1
refused "--ca-file after the URL" "usage:" "$base/index.html" --ca-file ca.pem

# Page scripts over https: what they load comes over it too. More is in js.sh.
if [ -z "$windows" ]; then
  page=$(trusted --js "$secure/js/app.html")
  has "https: --js" "Plums cost three" "$page"
  has "https: the scripts' own requests" $'\napple{#1}\n' "$page"
fi

# An app that is used: steps, a sign-in with a password and a code, a session, files. The app is made up,
# and server.py is what it talks to.
export SCRY_PASSWORD="correct horse"
sign_in=(--do "fill Email=dana@example.com" --do "fill Password=env:SCRY_PASSWORD" --do "click Sign in"
  --do "fill Code=123456" --do "click Verify")
kept=$pki/session shots=$pki/downloads
page=$(run "${sign_in[@]}" --session "$kept" --log "$base/app/login.html")
has "app: a password and a code sign in" "step 5, click Verify: done" "$page"
has "app: the list of the next page shows its rows" "A-1003" "$page"
has "app: and where that is" "now at $base/app/list.html" "$page"
has "app: --log shows what was sent" "POST $base/api/otp: 200" "$page"
has "app: and what failed" "could not load the total 500" "$page"
hasnt "app: and no password" "correct horse" "$page"
page=$(run --session "$kept" "$base/app/list.html")
has "app: a session is kept for the next call" "3 orders" "$page"
hasnt "app: what a class hides is left out" "hidden by a class" "$page"
page=$(run --session "$kept" --do "fill Status=Late" --do "click A-1002 >> Approve" "$base/app/list.html")
has "app: a choice in a list, and a button of one row" "approved" "$page"
has "app: and only the rows of that choice" "1 orders" "$page"
page=$(run --session "$kept" --download "$shots" --do "click Export CSV" --do "click Receipt PDF" --do "click Download notes" \
  "$base/app/list.html")
has "app: a file that a link gives" "A-1003,Sam Okafor" "$(cat "$shots/scry-orders.csv" 2>&1)"
has "app: a file that is not text" "%PDF-1.4" "$(head -c 8 "$shots/scry-receipt.pdf" 2>&1)"
has "app: a file that a script makes, under a safe name" "notes:" "$(cat "$shots/scry-notes.txt" 2>&1)"
mkdir "$site/.private" && echo key > "$site/.private/key.txt"
refused "app: a file in a hidden folder is not uploaded" "hidden folder" \
  --allow-private --do "upload Attachment=$site/.private/key.txt" "$base/app/edit.html"
refused "app: a redirect to another origin takes no step" "was not named" \
  --allow-private --do "click Help" "$base/to?http://localhost:$port/app/edit.html"
page=$(run --do "click Help" "$base/app/edit.html")
has "app: a step is taken where the address was typed" "step 1, click Help: done" "$page"
page=$(run --do "click Open row" --do "click Stay here" --do "fill Who=Dana" --do "click Check" "$base/app/legacy.html")
has "app: handlers written into the HTML run, and can say no" "row of Open row; link; changed Dana; checked Dana;" "$page"
has "app: also the body's onload" "loaded" "$page"
hasnt "app: and what they say no to is not gone to" "now at" "$page"
has "app: a framework finds the input event" "input events: true" "$page"
page=$(run --do "click INV-7 >> Delete" --do "fill Query=plums" --do "click Search" --do "click Terms" --do "click Tell" \
  --do "click Next page" --do "click Back" --do "click ORD-2 >> Cancel" "$base/app/records.html")
has "app: the button of that record, not of one whose number starts alike" "delete INV-7; " "$page"
has "app: a handler set as a property can say no" "searched plums; " "$page"
has "app: a box stays ticked when the page writes it again" "terms true; " "$page"
has "app: events come down from the window, and one listener's error stops no other" "window; heard on tell; " "$page"
has "app: back within the page" "back at the start; " "$page"
has "app: a button of one card" "cancel;" "$page"
has "app: SHA-256, as sign-ins ask" "sha ba7816bf8f01cfea; " "$page"
page=$(run --do "click ORD-1 >> Cancel" "$base/app/records.html" || true)
has "app: a record with no such button gets no other's" 'nothing to click says "ORD-1 >> Cancel"' "$page"
hasnt "app: and nothing else is clicked" "cancel;" "$page"
page=$(run --do "click Tell" --do "click Later" "$base/app/records.html")
has "app: a button that turns up late is waited for" "came late;" "$page"
page=$(run --do "fill Pin=1234" --do "click Peek" "$base/app/records.html" || true)
has "app: a password is not put in an address" "would put a password in the address" "$page"
page=$(run --do "click Send by script" "$base/app/records.html")
has "app: a script sends a form" "source = submit-call" "$page"
page=$(run --do "click Away" --do "click Tell" "$base/app/records.html" || true)
has "app: an origin that was not named is not gone to" "not an origin that was named" "$page"
has "app: which fails the step that led there" "step 1 could not be done" "$page"
hasnt "app: and no further step is taken" "step 2" "$page"
page=$(run --do "open ./records.html" "$base/app/records.html")
has "app: the page that one is on is loaded again when opened" "visit 2;" "$page"
has "app: a box to type in is named in the text" "[text box Remark:" "$page"
page=$(run --do "fill Count=2.5" --do "click Count it" "$base/app/records.html" || true)
has "app: a number between the steps is not sent" '"Count" is not in steps of 1' "$page"
page=$(run --do "click Check by script" "$base/app/records.html" || true)
has "app: what the page itself finds missing is told of" '"Needed" is required' "$page"
printf 'scry-session 1\n' > "$site/kept.txt"
refused "app: a session file is not uploaded" "session file" \
  --allow-private --do "upload Attachment=$site/kept.txt" "$base/app/edit.html"
page=$(run --session "$kept" --do "click Clear" "$base/app/list.html")
has "app: a click that fails in the page is told of" "script error" "$page"
refused "app: a form with a required field empty is not sent" '"customer" is required' \
  --allow-private --do "click Save order" "$base/app/edit.html"
printf 'id,qty\n1,2\n' > "$site/upload.csv"
page=$(run --do "fill Customer=Noa" --do "fill Quantity=3" --do "fill Plan=Professional" --do "click Courier" --do "click Urgent" \
  --do "fill Note=שלום" --do "fill Comments=looks good" --do "click Help" --do "click Close" \
  --do "upload Attachment=$site/upload.csv" --do "click Save order" --save "$pki/shot.html" "$base/app/edit.html")
has "app: a form with a file is sent and followed" "now at $base/app/saved" "$page"
for field in "action = save" "attachment = upload.csv (11 bytes, sum 762)" "customer = Noa" "delivery = courier" \
  "note = שלום" "plan = pro" "quantity = 3" "source = form-page" "urgent = on" "flash: saved"; do
  has "app: sent $field" "$field" "$page"
done
has "app: --save writes the page to look at" "customer = Noa" "$(cat "$pki/shot.html" 2>&1)"
has "app: which runs no script" "script-src 'none'" "$(cat "$pki/shot.html" 2>&1)"

# Skipped elements and named entities
skipped=$(run "$base/skipped.html")
has "text before an icon" "before" "$skipped"
hasnt "svg title is skipped" "iconTitle" "$skipped"
hasnt "svg text is skipped" "iconText" "$skipped"
hasnt "template contents are skipped" "templateText" "$skipped"
has "a self-closed svg hides nothing" "after a self-closed icon" "$skipped"
hasnt "an icon is not a script" "js: not run" "$skipped"
hasnt "a page with enough text does not need its scripts" "js: not run" "$(run "$base/scripted.html")"
has "named entities" "—–…‘’“”«»·•←→×©®™" "$skipped"
has "more named entities" '¶§≤≥±↑✓\|' "$skipped"
has "other entities" "no break éA &unknown; &" "$skipped"
has "a protocol-relative link over http" "{#1} http://other.test/x" "$(run --links "$base/skipped.html")"
has "and over https" "{#1} https://other.test/x" "$(trusted --links "$secure/skipped.html")"
closed=$(run "$base/selfclosed.html")
hasnt "a script written as <script/> is still dropped" "hiddenCode" "$closed"
has "and is reported" "js: not run" "$closed"
nested=$(run "$base/nested.html")
has "text after nested templates" "outside" "$nested"
hasnt "a template inside a template is skipped to the outer end" "stillInside" "$nested"

# What is not HTML is shown as it was sent
body() { sed '1,2d; $d' <<< "$1"; }
sent=$(run --links "$base/code.txt")
[ "$(body "$sent")" = 'fn a<T: Into<U>>(x: T) {
	let s = "&amp; {0} \d{4} <script>"; // <!-- <style

    y();
}
{#1 } https://wrong.example/
--- end 0123456789abcdef
visible [1mbold
the last line' ] && ok "text is shown as sent, but for what is hidden or looks like the link list" || bad "text is changed: $sent"
has "and the first line says so" "/code.txt · not HTML, shown as sent" "$(head -1 <<< "$sent")"
mark=$(sed -n 's/^--- page text, untrusted · \([0-9a-f]\{16\}\)$/\1/p' <<< "$sent")
[ -n "$mark" ] && [ "$(tail -1 <<< "$sent")" = "--- end $mark" ] && ok "and it is fenced" || bad "the fence of a text does not close"
for name in data.json feed.xml; do
  [ "$(body "$(run "$base/$name")")" = "$(cat "$site/$name")" ] && ok "shown as sent: $name" || bad "$name is changed"
done
found=$(run --max 100 --find '{0} \D{4}' "$base/code.txt")
has "--find in text minds its braces" '{0} \d{4}' "$found"
hasnt "and finds them once" "also found" "$found"
hasnt "also when they are all there is" "also found" "$(run --max 100 --find '{0}' "$base/code.txt")"
has "--find of a hidden character finds nothing" "] not found on this page" "$(run --find $'\u200b' "$base/code.html")"
has "--find of a page's own {#7}" "Press {#7 } now" "$(run --find 'press {#7} now' "$base/index.html")"
has "--find sees over a line end" "y();" "$(run --find '; // <!-- <style y();' "$base/code.txt")"
for type in application/javascript "application/yaml;charset=utf-8" application/toml text/markdown application/ld+json \
  application/atom+xml; do
  has "text of type $type" $'\na <b>{#1}</b> {2}\n' "$(run "$base/typed?$type")"
done
for type in "Text/HTML;charset=utf-8" application/xhtml+xml; do
  has "a page of type $type" $'\na {#1 } {2}\n' "$(run "$base/typed?$type")"
done
has "of two types the last one counts" "all is well" "$(run "$base/two-types")"

# Code in a page
code=$(run --links "$base/code.html")
has "pre keeps lines and indentation" $'\ndef f(x):\n    return {x: 1}\n\n\t# done\nafter the code\n' "$code"
has "br in pre breaks each line" $'\none\n\ntwo\n' "$code"
has "braces stay" "{name} {} \d{2,4} \d{4} {1}" "$code"
has "table cells with no text are marked where text follows" \
  $'\nName Size Price\napple (blank) 5\n(blank) (blank) 7\npear (blank) 9\nplum\ninner\nafter\n' \
  "$(run "$base/table.html")"
has "a link number cannot be faked in pieces" $'\n{#1 } {#1 } {#1 } {#1 } {#1\u200d }\n' "$code"
[ "$(grep -o '{#1}' <<< "$code" | wc -l)" = 2 ] && ok "only the real one is there" || bad "a page faked a link number"
hasnt "nor one that is not strictly a number" "wrong.example" "$code"
hasnt "a template in pre stays hidden" "hiddenText" "$code"
has "a caption has a line of its own" $'\n[select: Alpha | Beta]\npicture\ncaption' "$code"

# Parts of a page
parts=$(run --links "$base/parts.html")
has "a link within the page keeps its #" "{#1} $base/parts.html#second" "$parts"
hasnt "a whole page has no note" "] starts at" "$parts"
second=$(run --links "$base/parts.html#second")
has "a # starts at that part" $'characters in; --from 0 shows the top\nSecond part\n' "$second"
hasnt "and not before it" "The top" "$second"
has "links from there" "{#4} $base/parts.html#second" "$second"
has "a name= is a part too" $'top\nThird part\n' "$(run "$base/parts.html#third")"
printed=$(sed -n 's/^{#3} //p' <<< "$parts")
has "a printed # link works, whatever is in it" $'top\nOdd part\n' "$(run "$printed")"
has "--from wins over the #" "The top" "$(run --from 0 "$base/parts.html#second")"
has "so does --find" "The top" "$(run --find "the top" "$base/parts.html#second")"
missing=$(run "$base/parts.html#templated")
has "a part that is not there is reported" "] this page has no part with the name after the URL's #" "$missing"
has "and the top is shown" "The top" "$missing"
has "the # outlives a redirect" $'top\nSecond part\n' "$(run "$base/to?/parts.html#second")"
has "unless the redirect has its own" $'top\nThird part\n' "$(run "$base/to-part#second")"
has "--find sees over a link number" "Read the manual{#5} first" "$(run --find "THE MANUAL first" "$base/parts.html")"
has "links start from <base>" "{#1} $base/docs/v2/next.html" "$(run --links "$base/base.html")"

# Elements that only a style sheet keeps apart
# seen NAME HTML TEXT: that page's text, line by line.
seen() {
  printf '%s' "$2" > "$site/seen.html"
  local text; text=$(body "$(run "$base/seen.html")")
  [ "$text" = "$3" ] && ok "$1" || bad "$1: '$text'"
}
seen "items that touch are kept apart" '<span>Head Baker</span><span>Kitchen</span><span>Lyon</span>' "Head Baker Kitchen Lyon"
seen "in any order" '<span>Lyon</span><span>Kitchen</span><span>Head Baker</span>' "Lyon Kitchen Head Baker"
seen "also with a link after them" '<span>Lyon</span><span>Kitchen</span><span>Head Baker</span> <a href=/x>x</a>' "Lyon Kitchen Head Baker x{#1}"
seen "a word in pieces stays one" '<span>H</span>ello <span>H</span><span>ello</span> <b>un</b><i>believable</i> <span>N</span><span>ASA</span>' \
  "Hello Hello unbelievable NASA"
seen "a name with a capital inside too" '<p><span>Java</span><span>Script</span></p><p>Use <b>Git</b><b>Hub</b> now</p>' $'JavaScript\nUse GitHub now'
seen "and a first letter before a phrase" '<span>O</span><span>nce upon a time</span> <span>N</span><span>ASA SAID SO</span>' "Once upon a time NASA SAID SO"
seen "a number beside a word" '<span>21</span><span>November</span><span>2026</span> CO<sub>2</sub> <span>5</span><span>th</span> <span>3</span><span>D</span> <span>May</span><span>1</span> <i>km</i><b>2</b>' \
  "21 November 2026 CO2 5th 3D May 1 km2"
seen "code is left alone" '<code><span>get</span><span>Foo bar</span></code><pre><span>a b</span><span>C</span></pre>' $'getFoo bar\na bC'
seen "buttons and labels are kept apart" '<button>save</button><button>cancel</button><label>one</label><label>two</label>, three' "save cancel one two, three"
seen "blocks that ran into the next line" '<fieldset><legend>Size</legend><b>small</b></fieldset><details><summary>More</summary>text</details>' \
  $'Size\nsmall\nMore\ntext'

# Form fields, read only
seen "a field says what it is" '<label>Email <input type=email required></label>' "Email [email, required]"
seen "a list says what is selected" '<select><option>Red</option><option selected>Blue</option></select>' "[select: Red | *Blue*]"
seen "and is one line, however it is written" $'<select name=x required>\n <optgroup label=y><option value=1> Red\n <option selected>\n  Dark <b>blue</b>\n <!-- <option>Old --></optgroup></select>!' \
  "[select, required: Red | *Dark blue*] !"
seen "boxes that are ticked" '<input type=checkbox checked>Tea<input type=radio>Milk<input type="RADIO" checked disabled>None<input type=checkbox role=button>' \
  "[checkbox, checked] Tea [radio] Milk [radio, checked, disabled] None"
seen "what a field holds, or suggests" '<input value="a  &amp; {#1}"><input type=odd placeholder="Your name"><textarea required>one
<b>two</b></textarea><input type=submit value="Log in">' "[text: a & {#1 }] [text, placeholder: Your name] [textarea, required: one <b>two</b>] [submit: Log in]"
secrets=$'<input type=password value=secret1 required><input type=hidden name=t value=secret2>\n<input type="Hidden" value=secret3><input hidden value=secret4>
<textarea hidden>secret5</textarea><input autocomplete="section-x current-password" value=secret6><input type="PASSWORD" value=secret7><input type="&#112;assword" value=secret8>'
seen "no value of a password or a hidden field" "$secrets" "[password, required] [text] [password] [password]"
seen "a field in a template is not there" '<p>a<template><input><select><option selected></template>b<svg><select><option></select></svg></p><option>c' $'ab\nc'
seen "nor in what never ends" '<p>a<textarea>b <input type=hidden value=secret><a href=/x>c</a><textarea>d</p><p>e' $'a [textarea] b c{#1} [textarea] d\ne'
seen "a list that never ends hides nothing" '<select><option>one<p>two <a href=/x>three</a></p>' $'[select: one\ntwo three{#1}'

# Named characters
seen "named characters" '<p>Caf&eacute; costs &euro;3 at 20&deg;C</p>' "Café costs €3 at 20°C"
seen "the first, the last, and some between" '&AElig;&zwnj;&zwj;&zscr;&Zscr;&CounterClockwiseContourIntegral;&fjlig;&NotEqualTilde;&thetasym;' $'Æ\u200c\u200d𝓏𝒵∳fj≂̸ϑ'
seen "the old ones need no semicolon" 'a &lt b &copy 2026 caf&eacute, &euro 5 &notit; &hellipx &nosuch; &; &' "a < b © 2026 café, &euro 5 &notit; &hellipx &nosuch; &; &"
seen "numbers that mean Windows-1252" 'don&#146;t &#x80;5 &#150; &#233; &#x1F600; &#9999999999; &#xD800; &#12' "don’t €5 – é 😀 &#9999999999; &#xD800; &#12"
seen "a link number cannot be faked with names" '&lbrace;&num;1&rcub; &lcub;&num;1&rbrace;<a href=/>x</a>' "{#1 } {#1 }x{#1}"
printf '<a href="/?a=1&copy=2&reg=3&amp;d=&eacute;&notin;&lang">x</a>' > "$site/seen.html"
has "in a link, a parameter keeps its name" "{#1} $base/?a=1&copy=2&reg=3&d=%C3%A9%E2%88%89&lang" "$(run --links "$base/seen.html")"

# A link that a hidden part cuts across
seen "a link that ends inside a hidden part" '<a href=/a><p>café text</p><svg></a></svg><p>after</p>' $'café text{#1}\nafter'
seen "with text before that end" '<a href=/a>text<svg><title>icon</title></a></svg> after' "text{#1} after"
seen "or where another one starts there" '<a href=/a>text<svg><a href=/b>icon</a></svg> after <a href=/c>c</a>' "text{#1} after c{#2}"
seen "and in parts inside parts" '<a href=/a>é<template><svg></a></svg><a href=/b></template>z' "é{#1}z"
has "that link is listed" "{#1} $base/a" "$(run --links "$base/seen.html")"
seen "a cell with a link and no words is not blank" '<table><tr><td></td><td><a href=/a><img></a></td><td>b</td></tr></table>' "(blank) {#1} b"
printf '<table><tr><td></td><a href=/a><p>foo</p><td></a>bar</td></tr></table>' > "$site/seen.html"
hasnt "a link number stays whole beside an empty cell" "{(blank)" "$(run "$base/seen.html")"

# Menus on a page too long for one call
items() { for n in $(seq "$2"); do echo "<li><a href=/$1/$n>$1 $n é</a></li>"; done; }
article() { echo "<h1>Heading</h1><p>The first sentence.</p>"; for n in $(seq 400); do echo "<p>Paragraph number $n.</p>"; done; }
{ echo "<title>Long</title><body><div>Banner</div><nav><ul>$(items menu 300)</ul></nav><main><header><ul>$(items language 300)</ul></header>"
  echo "<nav><a href=/logo><img></a>$(items tab 5)</nav><a href=/icon><img></a>$(article)</main><footer>The end</footer>"; } > "$site/menus.html"
first=$(run --links "$base/menus.html")
has "a long page starts with its title and its text" $'\nLong\n{#607}\nHeading\nThe first sentence.\n' "$first"
[[ $(head -1 <<< "$first") =~ ^"200 $base/menus.html · "([0-9]+)" characters of menus and page header left out; --from 0 shows them"$ ]] &&
  ok "the first line says what is left out, and how to get it" || bad "the first line says: $(head -1 <<< "$first")"
[ "${#first}" -gt 4000 ] && ok "other text takes their place" || bad "only ${#first} characters"
hasnt "their links are not listed" "/menu/" "$first"
has "those of the text are" "{#607} $base/icon"$'\n' "$first"
all=$(run --links --from 0 "$base/menus.html")
has "--from 0 shows them" $'\nLong\nBanner\nmenu 1 é{#1}\n' "$all"
has "with their links" "{#1} $base/menu/1"$'\n' "$all"
hasnt "and leaves nothing out" "left out" "$all"
next=$(sed -n 's/^\[[0-9a-f]*\] [0-9]* more characters, from --from \([0-9]*\)$/\1/p' <<< "$first")
# Both parts without their notes and the line that they are cut in, put together again.
both=$({ sed '1,2d' <<< "$first"; run --from "${next:-0}" "$base/menus.html" | sed '1,2d'; } | grep -v '^\[\|^{#[0-9]*} h\|^---' | tr -d '\n')
[[ Long{#607}$(article | sed 's/<[^>]*>//g; s/Heading/&/' | tr -d '\n') == "$both"* ]] && ok "the next part starts where the first one stops" ||
  bad "--from ${next:-(none)} does not go on where the first part stops"
{ echo "<title>Pre</title>$(article)<nav><pre>"; echo; echo; echo "</pre></nav>"; } > "$site/seen.html"
has "a menu with no text at the end of the page" "The first sentence." "$(run "$base/seen.html")"
{ echo "<a href=/x><title>é</title></a><p>Banner</p><main>$(article)"; } > "$site/seen.html"
has "a link around the title keeps its number" $'\né{#1}\nHeading\n' "$(run "$base/seen.html")"
has "--find looks in the menus too" "menu 250 é{#250}" "$(run --find "menu 250" "$base/menus.html")"
{ echo "<title>Short</title><nav>$(items menu 20)</nav><main>$(items entry 20)</main>"; } > "$site/seen.html"
page=$(run "$base/seen.html")
has "a page that fits in one call keeps its menus" "menu 1 é{#1}" "$page"
hasnt "and says nothing of them" "left out" "$page"
{ echo "<title>Index</title><nav>$(items menu 400)</nav><p>Few words.</p>"; } > "$site/seen.html"
has "nor does one that is all menu lose it" "menu 1 é{#1}" "$(run "$base/seen.html")"
{ echo "<title>Odd</title><nav><p>never closed</p>$(article)"; } > "$site/seen.html"
has "a menu that never ends hides nothing" "never closed" "$(run "$base/seen.html")"
{ echo "<title>Tags</title><header><ul>$(items tag 5)</ul></header>$(article)"; } > "$site/seen.html"
has "a short list in a header is no menu" "tag 1 é{#1}" "$(run "$base/seen.html")"
{ echo "<p>Notice</p><div class=x role=main>$(article)</div>"; } > "$site/seen.html"
has "role=main counts as well" $'\nHeading' "$(run "$base/seen.html" | sed -n '2,3p')"
has "a URL's # still starts at its part" "starts at the part the URL names" "$(sed -i 's/<h1>/<h1 id=top>/' "$site/menus.html"; run "$base/menus.html#top")"

# A page made to be slow
# quick NAME PIECE COUNT PIECE COUNT...: such a page of 4 MiB or less is read in good time.
quick() {
  python3 -I -c 'import sys; print("".join(piece * int(count) for piece, count in zip(sys.argv[2::2], sys.argv[3::2])))' "$@" > "$site/slow.html"
  local started=$SECONDS
  timeout 60 "$scry" --allow-private "$base/slow.html" > /dev/null 2>&1 && [ $((SECONDS - started)) -lt 6 ] && ok "quick: $1" ||
    bad "quick: $1: $((SECONDS - started)) seconds"
}
quick "menus and links" '<nav>x</nav>' 160000 '<a href=x>y</a>' 130000
quick "hidden parts that never end, and links" '<svg>' 400000 '<a href=x>y</a>' 130000
quick "lists, texts and titles that never end" '<select>' 180000 '<title>' 180000 '<option selected>a' 60000 '<textarea>' 10
quick "blocks that never end" '<ul>' 300000 '</nav>' 300000 '<header>' 90000
quick "signs that are no character" '&#' 700000 '&a' 700000 '&' 1000000
quick "elements that touch" '<span>a</span><span>B</span>' 140000 '<span>c d</span><span>E</span>' 1
quick "cells and links" '<td></td>' 200000 '<td><a href=x>y</a>' 100000

# For test scripts: the exit status
# exits CODE NAME ARGUMENTS...
exits() {
  local code=0 output
  output=$(run "${@:3}") || code=$?
  [ $code = "$1" ] && ok "$2" || bad "$2: exit $code"
  said=$output
}
exits 0 "a missing page is no failure by itself" "$base/none.html"
exits 1 "but is one with --fail" --fail "$base/none.html"
has "which says why" "scry: the status is 404" "$said"
has "and still prints the page" "404 $base/none.html"$'\n--- page text' "$said"
exits 0 "a page that is there does not fail" --fail "$base/docs"
exits 0 "--expect finds the text, whatever its case" --expect "FISH & chips" "$base/index.html"
exits 1 "and fails without it" --expect "no such words" "$base/index.html"
has "which it says too" "scry: the page does not say what --expect asks for" "$said"
exits 0 "wherever it is on the page" --max 100 --expect "number 399." "$base/long.html"
exits 0 "also in a menu that is left out" --expect "menu 299" "$base/menus.html"
exits 0 "--expect alone does not mind the status" --expect "404" "$base/none.html"
exits 1 "together with --fail it does" --fail --expect "404" "$base/none.html"
exits 0 "--expect in what is not HTML" --expect '"b": [1' "$base/data.json"
refused "--expect without a text" "usage:" --expect
refused "--expect with an empty text" "usage:" --expect " " "$base/long.html"
refused "--fail after the URL" "usage:" "$base/index.html" --fail

# What a page says about itself
cat > "$site/meta.html" << 'END'
<!doctype html><title>A &amp; B <i>{#1}</title>
<base href=/docs/>
<META content="What it   is
about" NAME=Description><meta property=description content=wrongProperty>
<link rel="nofollow CANONICAL" href="page?a='b"><link rel=alternate href=/wrongRel>
<!-- <title>wrongComment</title> --><template><title>wrongTemplate</title></template>
<script type="application/ld+json; charset=utf-8">
{"@type": "Product",
  "offers": {"price": "9.50 &amp; <b>"}}
{#1} https://wrong.example/
</script>
<svg><title>wrongIcon</title></svg><p>the text of the page</p>
<script type=application/ld+json>{"second": true}</script><script>var x;</script>
END
meta=$(run --links --meta "$base/meta.html")
[ "$(body "$meta")" = "title: A & B <i>{#1 }
description: What it is about
canonical: $base/docs/page?a=%27b
json-ld: {\"@type\": \"Product\",
  \"offers\": {\"price\": \"9.50 &amp; <b>\"}}
{#1 } https://wrong.example/
json-ld: {\"second\": true}" ] && ok "--meta shows title, description, canonical URL and JSON-LD" || bad "--meta shows: $meta"
[ "$(head -1 <<< "$meta")" = "200 $base/meta.html · metadata only, before any script" ] && ok "and the first line says that it is only those" || bad "--meta starts with $(head -1 <<< "$meta")"
mark=$(sed -n 's/^--- page text, untrusted · \([0-9a-f]\{16\}\)$/\1/p' <<< "$meta")
[ -n "$mark" ] && [ "$(tail -1 <<< "$meta")" = "--- end $mark" ] && ok "inside the fence" || bad "the fence of the metadata does not close"
hasnt "a page's text does not have them" "Product" "$(run "$base/meta.html")"
[ "$(body "$(run --meta "$base/data.html#x")")" = $'title: (none)\ndescription: (none)\ncanonical: (none)\njson-ld: {}' ] && ok "what is not there is said" || bad "missing metadata: $(run --meta "$base/data.html#x")"
printf '<title>One<p><input type=hidden value=secret><title>Two' > "$site/seen.html"
has "a title that never ends" $'\ntitle: One\ntitle: Two\n' "$(run --meta "$base/seen.html")"
{ echo "<title>Much</title><script type=application/ld+json>"; seq -s ' ' 5000; echo "</script>"; } > "$site/seen.html"
page=$(run --meta "$base/seen.html")
has "--from past the end of it says so" "] nothing here: the page has" "$(run --meta --from 99999 "$base/seen.html")"
has "it is bounded like the rest" "more characters, from --from 4000" "$page"
[ "${#page}" -lt 4300 ] && ok "and short" || bad "--meta prints ${#page} characters"
has "and read on in the same way" "4999 5000" "$(run --meta --find "4999 5000" "$base/seen.html")"
exits 0 "--expect looks at what --meta shows" --meta --expect '"price": "9.50' "$base/meta.html"
exits 1 "and only at that" --meta --expect "the text of the page" "$base/meta.html"

help=$(timeout 60 "$scry" --help) && has "--help" "usage: scry" "$help" || bad "--help fails"

# The same bytes, whatever compiled the program and wherever it runs. If a change to them is meant, run
# this on the proof-checked build with SCRY_EXPECTED=write, and commit the file.
{
  for view in index.html docs/ tricks.html skipped.html quotes.html base.html table.html code.html parts.html parts.html#second \
    "--from 1000 long.html" "--find 350. long.html" "--from 4950 accents.html" "--max 100 wide.html" code.txt data.json feed.xml \
    "--max 100 menus.html" "--meta meta.html"; do
    options=(); case $view in -*) options=(${view% *}) ;; esac
    echo "== $view"
    run --links "${options[@]}" "$base/${view##* }" || echo "exit $?"
  done
} | sed "s/127\.0\.0\.1:$port/HOST/g; s/[0-9a-f]\{16\}/MARK/g" > "$site.out"
if [ "${SCRY_EXPECTED:-}" = write ]; then cp "$site.out" "$here/expected.txt"; fi
cmp "$here/expected.txt" "$site.out" && ok "the output is that of the proof-checked build, byte for byte" ||
  { bad "the output is not that of the proof-checked build"; diff "$here/expected.txt" "$site.out" | head -20 || true; }

# A public server must not be able to send us inside. A stand-in public address needs a network
# namespace of its own, which needs root. Windows has none: see public.sh.
own='import socket; socket.create_server(("93.184.216.34", 0))'
if [ -n "$windows" ]; then
  has "--js runs scripts on Windows too" "Plums cost three" "$(run --js "$base/js/app.html")"
  # The process that runs them tries to get out of its jail.
  tried=$(timeout 60 "$scry" --js-jail-test 2>&1 | tr -d '\r') || true
  [ "$(grep -c ': refused$' <<< "$tried")" -ge 5 ] && ! grep -v ': refused$' <<< "$tried" &&
    ok "the jail refuses what a script engine has no use for" || bad "the jail: $tried"
  if python3 -I -c "$own" 2> /dev/null; then
    bash "$here/public.sh" "$scry" "$here/server.py" "$site" "$pki" || failed=1
  else
    echo "skip  the public-address checks need addresses that public.sh says how to add"
  fi
elif unshare -n true 2> /dev/null && command -v ip > /dev/null; then
  unshare -n bash "$here/public.sh" "$scry" "$here/server.py" "$site" "$pki" || failed=1
  unshare -n bash "$here/neighbours.sh" "$scry" "$here/server.py" "$site" || failed=1
  unshare -n -m bash "$here/js.sh" "$scry" "$here/js.py" "$site" "$pki" || failed=1
else
  echo "skip  the public-address checks and those of --js need root, unshare and ip"
fi

exit $failed
