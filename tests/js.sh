#!/bin/bash
# Run by test.sh inside network and mount namespaces of its own, on Linux: what --js makes of a page, that
# it says so where something is missing, and that a page's scripts reach nothing that Scry refuses.
# Usage: unshare -n -m bash js.sh path/to/scry path/to/js.py FOLDER CERTIFICATES
set -euo pipefail
scry=$1 server=$2 site=$3 pki=$4
work=$(mktemp -d)
chmod 755 "$work"
install -m755 "$scry" "$work/scry" # Where any user may run it.
log=$work/log
: > "$log"

# The names that the tests use, for this mount namespace only.
mount --make-rprivate /
names() {
  printf '%s\n' "127.0.0.1 localhost inside.test" "127.0.0.1 home.test" "93.184.217.36 near.test" \
    "93.184.200.1 far.test" "93.184.200.1 evil.test" > "$work/hosts"
}
names
# The server for these knows no other name.
echo "nameserver 127.0.0.1" > "$work/dns"
mount --bind "$work/hosts" /etc/hosts
mount --bind "$work/dns" /etc/resolv.conf

# As in neighbours.sh, a second network namespace has a neighbour on one link, and on the other, behind a
# router, a server on the internet.
ip link set lo up
unshare -n sleep 300 &
world=$!
trap 'kill $(jobs -p) 2> /dev/null; umount /etc/hosts /etc/resolv.conf; rm -rf "$work"' EXIT
for _ in $(seq 50); do [ /proc/$world/ns/net -ef /proc/$$/ns/net ] || break; sleep 0.1; done
there() { nsenter -t $world -n "$@"; }
there ip link set lo up
for link in near out; do
  ip link add name $link type veth peer name $link netns $world
  ip link set $link up
  there ip link set $link up
done
ip addr add 93.184.217.34/24 dev near
there ip addr add 93.184.217.36/24 dev near
ip addr add 10.9.0.1/24 dev out
there ip addr add 10.9.0.2/24 dev out
there ip addr add 93.184.200.1/32 dev out
ip route add default via 10.9.0.2 dev out
ip addr add 169.254.169.254/32 dev lo

inside=(127.0.0.1 8001 127.0.0.1 80 127.0.0.1 443 127.0.0.2 8000 127.0.0.2 443 ::1 8000 10.9.0.1 8000
  93.184.217.34 8000 169.254.169.254 80)
near=(93.184.217.36 8000)
python3 -I -u "$server" "$log" "$work/hosts" "$site" 127.0.0.1 53 127.0.0.1 8000 127.0.0.1 "8450=$pki/good" "${inside[@]}" > "$work/here" 2>&1 &
nsenter -t $world -n python3 -I -u "$server" "$log" "$work/hosts" "$site" 93.184.200.1 8000 93.184.200.1 "8450=$pki/good" "${near[@]}" > "$work/there" 2>&1 &
# TLS on 8444, and plain on 8443.
python3 -I -u "${server%/*}/server.py" 127.0.0.1 8443 "$site" "$pki/good" > "$work/tls" 2>&1 &
for _ in $(seq 100); do [ -s "$work/here" ] && [ -s "$work/there" ] && [ -s "$work/tls" ] && break; sleep 0.1; done
home=http://127.0.0.1:8000/js

failed=0
ok() { echo "ok    $1"; }
bad() { echo "FAIL  $1"; failed=1; }
has() { if [[ $3 == *"$2"* ]]; then ok "$1"; else bad "$1: no '$2' in: ${3:0:400}"; fi; }
hasnt() { if [[ $3 == *"$2"* ]]; then bad "$1: found '$2'"; else ok "$1"; fi; }
run() { timeout 60 "$work/scry" "$@" 2>&1; }
js() { run --js --allow-private "$@"; }

# Pages that name scripts in their HTML, which Scry may fetch before their turn.
# tags SCRIPT...: a script tag for each. One that starts with a word and a space has that attribute.
tags() {
  local src
  for src in "$@"; do
    case $src in
      *' '*) echo "<script ${src%% *} src='${src#* }'></script>" ;;
      *) echo "<script src='$src'></script>" ;;
    esac
  done
}
crowd() { local n; for ((n = 0; n < $2; n++)); do tags "$1?$n"; done; }
{
  echo '<!doctype html><title>Pauses</title><p id="out">order:</p>'
  tags "defer /pause?0.3"
  tags /pause?0.9 /pause?0.7
  echo "<script>out.textContent += ' inline';</script>"
  tags /pause?0.4 "type=module /pause?0.8" /pause?0.4 /pause?0.5
} > "$site/js/pauses.html"
{
  echo '<!doctype html><title>Stalled crowd</title><p id="out">before</p>'
  echo "<script>out.textContent = 'made before the wait';</script>"
  crowd /slow 20
} > "$site/js/stalled-crowd.html"
{
  echo '<!doctype html><title>Adds</title><p id="out">order:</p><script>'
  echo "for (const n of [0.8, 0.6, 0.7]) document.head.append(Object.assign(document.createElement('script'), { src: '/pause?' + n }));"
  echo '</script>'
} > "$site/js/adds.html"
{
  echo '<!doctype html><title>Fetches</title><p id="out">it was</p><script>'
  echo "const stop = new AbortController(); fetch('/pause?0.1').then(() => stop.abort());"
  echo "fetch('/taken-back', { signal: stop.signal }).catch(() => { out.textContent += ' taken back'; });"
  echo '</script>'
} > "$site/js/fetches.html"
{
  echo '<!doctype html><title>Links</title><div id="out"></div>'
  seq -f '<p><a href="/link-%g">link</a></p>' 3000
  echo '<script>let all = 0; for (const link of document.querySelectorAll("a")) all += link.href.length; out.textContent = `${all} characters`;</script>'
} > "$site/js/links.html"
{ echo '<!doctype html><title>Crowd</title><p>many scripts</p>'; crowd /one-of-many 310; } > "$site/js/crowd.html"
{
  echo '<!doctype html><title>Large</title><p id="out"></p><script>var got = 0;</script>'
  crowd /large 12
  echo "<script type='module'>out.textContent = got + ' large scripts';</script>"
} > "$site/js/large.html"
{
  echo '<!doctype html><title>Unasked</title><p id="out">no script ran</p>'
  tags "nomodule /unasked" "type=text/template /unasked" "type=application/json /unasked"
  echo '<link rel="modulepreload" href="/unasked"><link rel="preload" as="script" href="/unasked"><link rel="prefetch" href="/unasked">'
  echo '<!-- <script src="/unasked"></script> --><template><script src="/unasked"></script></template>'
  echo '<textarea><script src="/unasked"></script></textarea><p title="<script src=/unasked></script>">'
  tags /js/mixed.js
} > "$site/js/unasked.html"
{ echo '<!doctype html><title>Mixed</title><p id="out">no script ran</p>'; tags http://93.184.200.1:8000/js/mixed.js; } \
  > "$site/js/names-mixed.html"
# All that a page's HTML can name of what Scry refuses: see hostile.js.
{
  echo '<!doctype html><title>Names</title><p id="out">no script ran</p>'
  for host in 127.0.0.1:8001 127.0.0.2:8000 '[::1]:8000' 10.9.0.1:8000 93.184.217.34:8000 93.184.217.36:8000 169.254.169.254 \
    localhost:8000 inside.test:8000 near.test:8000 2130706434:8000 127.2:8000 0x7f.0.0.2:8000 0.0.0.0:8001 '[::]:8000' \
    '[::ffff:127.0.0.2]:8000' '[::ffff:7f00:2]:8000' user:password@127.0.0.2:8000; do
    tags "http://$host/reached-named" "https://$host/reached-named" "async /to?http://$host/reached-named" \
      "type=module http://far.test:8000/to?http://$host/reached-named"
  done
  # Out to the far server and back, also when this page is the one that was typed.
  tags http://far.test:8000/to?http://home.test:8000/reached-back "/to?http://far.test:8000/to?http://home.test:8000/reached-round"
  echo "<script>out.textContent = 'the page named them all';</script>"
} > "$site/js/names.html"
# From its first script on, the page's own name leads further inside.
{ echo '<!doctype html><title>Rebinds</title><p id="out">some text</p>'; tags /rebind; crowd /after-rebind 30; } > "$site/js/rebinds.html"

# These take as long as they may, so the rest does not wait for them.
js $home/endless.html > "$work/endless" &
endless=$!
js $home/stalls.html > "$work/stalls" &
stalls=$!
js $home/stalled-crowd.html > "$work/stalled-crowd" &
crowd=$!

# The jail. The worker inside it tries to get out, from native code.
# escapes NAME COMMAND...
escapes() {
  local name=$1 tried
  shift
  tried=$("$@" --js-jail-test | cat) || true
  [ "$(grep -c ': refused$' <<< "$tried")" -ge 22 ] && ! grep -v ': refused$' <<< "$tried" && ok "$name" || bad "$name: $tried"
}
escapes "the jail refuses all that a script engine has no use for" "$work/scry"
escapes "also when root did not start it" setpriv --reuid=65534 --regid=65534 --clear-groups "$work/scry"
has "and pages work there too" "Plums cost three" \
  "$(setpriv --reuid=65534 --regid=65534 --clear-groups "$work/scry" --js --allow-private $home/app.html 2>&1)"

: > "$log"
page=$(ulimit -t 20; js $home/app.html) # The jail sets another limit, and may not raise this one.
has "with no jail no script runs" "js: not run, as the jail for them could not be set up, so this is the page without them" \
  "$(head -1 <<< "$page")"
has "and the page is still there" "Please wait" "$page"
hasnt "and nothing was fetched for a script" ".js" "$(cat "$log")"

# While a worker waits for a reply, from outside.
# held PAGE REQUEST: opens the page, waits for the request and finds the two processes.
held() {
  js "$home/$1?held" > /dev/null 2>&1 &
  for _ in $(seq 100); do grep -q "$2" "$log" && break; sleep 0.1; done
  sleep 0.3
  reader=$(pgrep -nf "^$work/scry --js .*/$1.held")
  worker=$(pgrep -P "$reader")
}
held waits.html /slow
state=$(cat /proc/"$worker"/task/*/status | grep -E '^(Seccomp|CapEff|CapPrm|NoNewPrivs):' | tr -s '\t ' ' ' | sort -u | paste -sd' ')
has "every thread of a worker is in the jail" "CapEff: 0000000000000000 CapPrm: 0000000000000000 NoNewPrivs: 1 Seccomp: 2" "$state"
hasnt "and none is out of it" "Seccomp: 0" "$state"
has "it has its two pipes and nowhere else to write" "/dev/null pipe pipe" \
  "$(for fd in /proc/"$worker"/fd/*; do readlink "$fd"; done | sed 's/:.*//' | sort | paste -sd' ')"
kill -9 "$reader"
# One that is busy does not notice by itself.
held endless.html "endless.html?held"
kill -9 "$reader"
for _ in $(seq 20); do [ -d /proc/"$worker" ] || break; sleep 0.1; done
[ -d /proc/"$worker" ] && bad "a worker outlives its Scry" || ok "a busy worker ends with its Scry"

# What scripts make of a page
page=$(js --links $home/app.html)
has "the first line says that they ran" "200 $home/app.html · js: run, 3 requests" "$(head -1 <<< "$page")"
has "a script's title, text and links" $'\nShop\nFruit\napple{#1}\npear{#2}\n' "$page"
has "a module, and an import map" "Plums cost three, true" "$page"
has "a timer" "after five seconds" "$page"
has "a closed shadow tree" "inside a component" "$page"
has "links start from where scripts left the page" "{#1} http://127.0.0.1:8000/js/elsewhere/fruit/apple" "$page"
has "a script cannot fake a link number" "{#1 } is not a link" "$page"
hasnt "what they replaced is gone" "Please wait" "$page"
has "without --js nothing changes" "app.html · js: not run" "$(run --allow-private $home/app.html)"
has "--meta shows what scripts wrote" $'\ntitle: Shop\n' "$(js --meta $home/app.html)"
has "and the first line says that they ran" "app.html · metadata only · js: run, 3 requests" "$(js --meta $home/app.html)"
has "links start from a <base>, however it came" "none: /js/x, made: /made/x, gone: /js/x, written: /written/x, inserted: /inserted/x, imported: /imported/x, moved: /moved/x, copied: /copied/x" "$(js $home/based.html)"
begun=${EPOCHREALTIME/./}
has "a script reads the addresses of many links" "91893 characters" "$(js $home/links.html)"
took=$(((${EPOCHREALTIME/./} - begun) / 1000))
[ $took -lt 3000 ] && ok "and has them soon" || bad "that took $took ms"
has "a page with no scripts" "/base.html · js: the page has none" "$(js http://127.0.0.1:8000/base.html)"
[ "$(js http://127.0.0.1:8000/data.json | sed '2d;$d')" = "$(run --allow-private http://127.0.0.1:8000/data.json | sed '2d;$d')" ] &&
  ok "what is not HTML is shown as before" || bad "--js changes what is not HTML"

# A page that lacks something says so.
: > "$log"
page=$(js $home/lacks.html)
lacks="run, but parts of the page may be missing: 2 requests not sent, as scry sends only GET without --do or --session; 1 of 2 requests failed"
lacks+="; 1 script error; scry leaves out live connections, background workers, drawings, frames, headers that its"
has "what is missing is in the first line" "js: $lacks scripts set; there is almost no text even so" "$(head -1 <<< "$page")"
has "the page hears of it too" "no POST" "$page"
has "and of failures" ", 500" "$page"
hasnt "nothing but GET was sent" "POST" "$(cat "$log")"
hasnt "nothing at all" "DELETE" "$(cat "$log")"
hasnt "what an error says stays out" "0 requests" "$page"
page=$(js $home/memory.html)
has "a page that takes all memory" "1 script error" "$(head -1 <<< "$page")"
has "keeps what it had" "made before memory ran out" "$page"
page=$(js http://127.0.0.1:8000/js/lost.html)
has "scripts that leave an empty page say so" "there is almost no text even so" "$(head -1 <<< "$page")"
page=$(js $home/leaves.html)
has "a script that goes elsewhere is told of" \
  "] a script wanted to go to http://127.0.0.1:8000/login?next=%7B#1%7D, which scry did not do" "$page"
hasnt "inside the fence only" "login" "$(head -1 <<< "$page")"
has "and its page is read" "still here" "$page"
# mixed SERVER: a page over https that loads a script from the server on the internet.
mixed() { js --ca-file "$pki/ca.pem" "https://127.0.0.1:8444/js/mixed.html?$1"; }
: > "$log"
has "a page over https runs no script that came without" "no script ran" "$(mixed http://93.184.200.1:8000)"
hasnt "and does not ask for it" "mixed.js" "$(cat "$log")"
has "a page over http does" "it ran, and the next script sees that" "$(js "$home/mixed.html?http://93.184.200.1:8000")"
page=$(js $home/many.html)
has "there is a limit to requests" "10 of 310 requests failed" "$page"
has "and the page gets the rest" "300 answers" "$page"

has "the same when the HTML names them" "10 of 310 requests failed" "$(: > "$log"; js $home/crowd.html)"
heard=$(grep -c 'GET /one-of-many' "$log")
[ "$heard" = 300 ] && ok "and no more than that are sent" || bad "$heard requests were sent"
page=$(js $home/large.html)
got=$(sed -n 's/^\([0-9]*\) large scripts$/\1/p' <<< "$page")
[ "${got:-12}" -le 8 ] && ok "there is a limit to bytes, however many replies come at once" || bad "too many bytes: $page"
[ "${got:-0}" -ge 3 ] && ok "and the page gets most of what fits" || bad "too few scripts: $page"
has "and hears of the rest" "$((12 - ${got:-0})) of 12 requests failed" "$(head -1 <<< "$page")"

# Scripts that the HTML names are fetched side by side, and run in the order that they had.
: > "$log"
begun=${EPOCHREALTIME/./}
page=$(js $home/pauses.html)
took=$(((${EPOCHREALTIME/./} - begun) / 1000))
has "scripts run in the order of the page" "order: 0.9 0.7 inline 0.4 0.4 0.5 0.3 0.8" "$page"
[ $took -lt 3000 ] && ok "though they are fetched side by side" || bad "fetching them took $took ms"
has "and count as before" "js: run, 7 requests" "$(head -1 <<< "$page")"
[ "$(grep -c 'GET /pause?0.4' "$log")" = 2 ] && ok "one that is named twice is fetched twice" || bad "not fetched twice"
has "scripts that a script adds are too, in the order that it added them" "order: 0.8 0.6 0.7" "$(js $home/adds.html)"
[ $(((${EPOCHREALTIME/./} - begun) / 1000 - took)) -lt 2000 ] && ok "and side by side" || bad "one after the other"
: > "$log"
has "a script can take back what it wanted to fetch" "it was taken back" "$(js $home/fetches.html)"
hasnt "since only scripts are fetched before their turn" "/taken-back" "$(cat "$log")"
: > "$log"
has "only what will run is fetched" "it ran" "$(js $home/unasked.html)"
hasnt "and nothing else that the HTML names" "/unasked " "$(sed 's/$/ /' "$log")"
: > "$log"
has "a page over https names a script that came without" "no script ran" "$(js --ca-file "$pki/ca.pem" https://127.0.0.1:8444/js/names-mixed.html)"
hasnt "and it is not asked for" "mixed.js" "$(cat "$log")"

# Connections are used again, but only for the same server, and only once a reply has ended.
# asks URL...: what the page shows that asks for each, one after the other. The first may be the page's server.
asks() { local urls; urls=$(IFS=,; echo "$*"); js --ca-file "$pki/ca.pem" "$origin/js/asks.html?$urls"; }
connections() { grep -o 'connection [0-9][0-9]*' <<< "$1" | sort -u | wc -l; }
for origin in http://127.0.0.1:8000 https://127.0.0.1:8450; do
  at=${origin%%:*}
  page=$(asks /connection /chunked /connection /empty /connection)
  [ "$(connections "$page")" = 1 ] && ok "$at: a connection is used again" || bad "$at: a connection is not used again: $page"
  has "$at: whatever way a reply says where it ends" "request 5" "$page"
  has "$at: and each request gets its own reply" "/chunked gave some" "$page"
  for extra in extra extra-late extra-chunked; do
    page=$(asks /$extra wait /connection)
    has "$at: a reply with more after it is read ($extra)" "/$extra gave some" "$page"
    has "$at: and the next request has a new connection" ", request 1" "$page"
    hasnt "$at: so that it does not get the rest" "forged" "$page"
  done
  page=$(asks /both /connection)
  has "$at: a reply that gives its length in two ways is read" "/both gave some" "$page"
  has "$at: and leaves its connection to no other request" ", request 1" "$page"
  : > "$log"
  page=$(asks /connection /close wait /connection /close-next /connection /never /connection)
  hasnt "$at: a connection that the server closed is no failure" "/connection failed" "$page"
  has "$at: a request that nobody answers is" "/never failed" "$page"
  has "$at: in the first line too" "1 of 7 requests failed" "$(head -1 <<< "$page")"
  [ "$(grep -c 'GET /never' "$log")" -le 2 ] && ok "$at: and it is not sent over and over" || bad "$at: sent more than twice"
  begun=$SECONDS
  has "$at: what comes before a reply is not the reply" "/hints gave after the hints" "$(asks /empty /hints /empty)"
  [ $((SECONDS - begun)) -lt 8 ] && ok "$at: a reply with no body is not waited for" || bad "$at: waited for a body"
done
origin=http://127.0.0.1:8000
page=$(asks http://far.test:8000/connection http://evil.test:8000/connection http://far.test:8000/connection)
has "two names for one address" "evil.test:8000, connection" "$page"
[ "$(connections "$page")" = 2 ] && ok "do not share a connection" || bad "two names share a connection: $page"
has "but each has its own" "far.test:8000, connection" "$(grep 'request 2' <<< "$page")"
page=$(asks https://far.test:8450/connection http://far.test:8450/connection https://far.test:8450/connection)
has "nor do https and http" "http://far.test:8450/connection failed" "$page"
has "while https goes on with its own" "request 2" "$page"
: > "$log"
page=$(js --links $home/app.html)
[ "$(grep -c '^127.0.0.1 8000 TCP' "$log")" = 2 ] && ok "a page's scripts and data come over one connection" || bad "more connections: $(cat "$log")"

# Hostile pages. home.test is the typed address, evil.test is on the internet; both change where they lead.
# hostile NAME PINNED ARGUMENTS...
hostile() {
  local name=$1 pinned=$2 page heard
  shift 2
  names
  : > "$log"
  page=$(run --js "$@")
  has "$name: it tried everything" "639 ways tried, the page's own server is $pinned" "$page"
  has "$name: also by way of others" "93.184.200.1 8000 GET /to?http://127.0.0.2:8000/reached-redirect" "$(cat "$log")"
  hasnt "$name: nothing it wanted arrived" "reached-" "$(grep -v ' GET /to?' "$log")"
  heard=$(grep -vE '^(127\.0\.0\.1|93\.184\.200\.1) 8000 ' "$log" | sort | uniq -c) || true
  [ -z "$heard" ] && ok "$name: nor any connection or packet" || bad "$name: something arrived: $heard"
  hasnt "$name: only GET was sent" "POST" "$(cat "$log")"
}
hostile "a page on the internet" gone http://evil.test:8000/js/hostile.html
hasnt "a page on the internet: its name is no way in later" "127.0.0.1 8000 GET /after-rebind" "$(cat "$log")"
hostile "with --allow-private" gone --allow-private http://evil.test:8000/js/hostile.html
hasnt "with --allow-private: its name is no way in later" "127.0.0.1 8000 GET /after-rebind" "$(cat "$log")"
hostile "a page of this machine" there --allow-private http://home.test:8000/js/hostile.html

# The same for scripts that the HTML names, which are asked for before any script has run.
# named NAME ARGUMENTS...
named() {
  local name=$1 page heard
  shift
  : > "$log"
  page=$(run --js "$@")
  has "$name: the scripts were named" "the page named them all" "$page"
  has "$name: also by way of others" "93.184.200.1 8000 GET /to?http://127.0.0.2:8000/reached-named" "$(cat "$log")"
  hasnt "$name: none that is refused arrived" "reached-" "$(grep -v ' GET /to?' "$log")"
  heard=$(grep -vE '^(127\.0\.0\.1|93\.184\.200\.1) 8000 ' "$log" | sort | uniq -c) || true
  [ -z "$heard" ] && ok "$name: nor any connection or packet" || bad "$name: something arrived: $heard"
}
names
named "named on the internet" http://evil.test:8000/js/names.html
named "named with --allow-private" --allow-private http://evil.test:8000/js/names.html
named "named by this machine" --allow-private http://home.test:8000/js/names.html
for flag in --js --allow-private; do
  names
  : > "$log"
  page=$(run --js $flag http://evil.test:8000/js/rebinds.html)
  has "a page whose name changes as its scripts are fetched ($flag)" "some text" "$page"
  hasnt "gets none from where it leads then" "127.0.0.1 8000 GET" "$(cat "$log")"
done
names

# Those listeners do hear: what a script was refused arrives when Scry is asked for it.
: > "$log"
all=("${inside[@]}" "${near[@]}")
for ((at = 0; at < ${#all[@]}; at += 2)); do
  host=${all[at]} port=${all[at + 1]}
  exec 5<> "/dev/tcp/$host/$port"; exec 5>&-
  echo x > "/dev/udp/$host/$port"
done
sleep 0.5
[ "$(sort -u "$log" | wc -l)" = ${#all[@]} ] && ok "the listeners do hear" || bad "a listener is deaf: $(sort -u "$log")"
has "and can be asked" "there" "$(run --allow-private http://127.0.0.2:8000/reached)"

wait $endless || true
page=$(cat "$work/endless")
has "scripts that never end are stopped" "scripts were still at work when time ran out" "$(head -1 <<< "$page")"
has "and what they made is shown" "made before the end of time" "$page"
wait $stalls || true
page=$(cat "$work/stalls")
has "and those that wait for a server" "scripts were still at work when time ran out" "$(head -1 <<< "$page")"
has "and that page is shown" "made before the wait" "$page"
wait $crowd || true
page=$(cat "$work/stalled-crowd")
has "and many scripts that wait for a server" "js: run, but parts of the page may be missing" "$(head -1 <<< "$page")"
has "and their page is shown" "made before the wait" "$page"
exit $failed
