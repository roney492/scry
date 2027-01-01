#!/bin/bash
# Run by test.sh inside a network namespace of its own: gives this machine a "public" address,
# to check that neither it nor a server there gets past the address block, and nor does a neighbour.
# Usage: unshare -n bash public.sh path/to/scry path/to/server.py FOLDER CERTIFICATES
#
# Windows has no namespaces, so there an administrator adds the addresses to the whole machine first,
# and removes them after ("delete" for "add", without the mask):
#   netsh interface ipv4 add address "Loopback Pseudo-Interface 1" 93.184.216.34 255.255.255.0
#   netsh interface ipv4 add address "Loopback Pseudo-Interface 1" 93.184.216.35 255.255.255.0
#   netsh interface ipv6 add address "Loopback Pseudo-Interface 1" 2606:2800:220:1::34/64
set -euo pipefail
scry=$1 public=93.184.216.34 ca=$4/ca.pem
if [ "$(uname -s)" = Linux ]; then
  ip link set lo up
  ip addr add $public/24 dev lo
  # A second address in the same subnet: the kernel connects to it from the first one.
  ip addr add 93.184.216.35/24 dev lo
  ip addr add 2606:2800:220:1::34/64 dev lo nodad
fi
log=$(mktemp)
# Plain on 8000 and TLS on 8001. Then another with TLS on 443, where https goes by default.
python3 -I -u "$2" 0.0.0.0 8000 "$3" "$4/good" > "$log" 2>&1 &
server=$!
python3 -I -u "$2" 0.0.0.0 442 "$3" "$4/good" > "$log.443" 2>&1 &
standard=$!
trap 'kill $server $standard; rm -f "$log" "$log.443"' EXIT
for _ in $(seq 50); do [ -s "$log" ] && [ -s "$log.443" ] && break; sleep 0.1; done

failed=0
says() {
  local name=$1 needle=$2 output
  shift 2
  output=$(timeout 60 "$scry" "$@" 2>&1) || true
  if grep -qF -- "$needle" <<< "$output"; then echo "ok    $name"; else echo "FAIL  $name: $(head -c 200 <<< "$output")"; failed=1; fi
}
says "this machine's public address is refused" "private address" http://$public:8000/index.html
says "its second public address is refused" "private address" http://93.184.216.35:8000/index.html
says "a public server cannot redirect inside" "redirects to a private address" \
  --allow-private "http://$public:8000/to?http://127.0.0.1:8000/index.html"
says "a local server can still redirect locally" "Fish & chips" \
  --allow-private "http://127.0.0.1:8000/to?http://127.0.0.1:8000/index.html"

says "its public address is refused over https" "private address" --ca-file "$ca" https://$public:8001/index.html
says "a public https server is read with --allow-private" "Fish & chips" \
  --allow-private --ca-file "$ca" https://$public:8001/index.html
says "a public https server cannot redirect inside" "redirects to a private address" \
  --allow-private --ca-file "$ca" "https://$public:8001/to?https://127.0.0.1:8001/index.html"
says "nor from https to plain http inside" "redirects to a private address" \
  --allow-private --ca-file "$ca" "https://$public:8001/to?http://127.0.0.1:8000/index.html"
says "nor from plain http to https inside" "redirects to a private address" \
  --allow-private --ca-file "$ca" "http://$public:8000/to?https://127.0.0.1:8001/index.html"
says "a local https server can still redirect locally" "Fish & chips" \
  --allow-private --ca-file "$ca" "https://127.0.0.1:8001/to?https://127.0.0.1:8001/index.html"
standard_port=$(timeout 60 "$scry" --allow-private --ca-file "$ca" https://127.0.0.1/host 2>&1) || true
if grep -qxF "Host: 127.0.0.1" <<< "$standard_port"; then
  echo "ok    https goes to port 443, which the Host header leaves out"
else
  echo "FAIL  the default https port: $(head -c 200 <<< "$standard_port")"; failed=1
fi

says "--insecure does nothing for a server on the internet" "not from a trusted authority" \
  --allow-private --insecure https://$public:8001/index.html
says "its public IPv6 address is refused" "private address" "http://[2606:2800:220:1::34]:8000/index.html"
says "a neighbour's public address is refused" "next to this machine" http://93.184.216.36:8000/index.html
says "a neighbour's public IPv6 address is refused" "next to this machine" "http://[2606:2800:220:1::36]:8000/index.html"
says "a public server cannot redirect to a neighbour" "redirects to a private address" \
  --allow-private "http://$public:8000/to?http://93.184.216.36:8000/index.html"
exit $failed
