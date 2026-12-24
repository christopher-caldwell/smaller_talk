# Invoked by the desktop app and the standalone setup tool on macOS.
# All paths are absolute. Only the public DER file is for sharing.
set -eu
umask 077
PATH=/usr/bin:/bin
ca=$1
out=$2
name=$3
case "$name" in ''|*[!a-z0-9.-]*) exit 1;; esac
mkdir -p "$ca" "$out"
work=$(mktemp -d "$out/.issue.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
if [ ! -f "$ca/root.pem" ]; then
    # Never silently replace an existing trust anchor.
    [ ! -e "$ca/root.key" ] && [ ! -e "$ca/root.cer" ] || exit 1
    cat > "$work/root.cnf" <<CONFIG
[req]
distinguished_name=dn
prompt=no
x509_extensions=ext
[dn]
CN=Smaller Talk local root for $name
[ext]
basicConstraints=critical,CA:TRUE,pathlen:0
keyUsage=critical,keyCertSign
subjectKeyIdentifier=hash
nameConstraints=critical,permitted;DNS:$name,excluded;IP:0.0.0.0/0.0.0.0,excluded;IP:0:0:0:0:0:0:0:0/0:0:0:0:0:0:0:0
CONFIG
    openssl ecparam -name prime256v1 -genkey -noout -out "$ca/root.key"
    openssl req -x509 -new -sha256 -days 730 -key "$ca/root.key" -config "$work/root.cnf" -out "$ca/root.pem"
    echo "$name" > "$ca/hostname"
fi
[ "$(cat "$ca/hostname")" = "$name" ] || exit 1
openssl x509 -in "$ca/root.pem" -checkend 0 -noout >/dev/null
openssl x509 -in "$ca/root.pem" -outform DER -out "$ca/root.cer"
if [ -f "$out/key.pem" ] && [ -f "$out/cert.pem" ] &&
   openssl x509 -checkend 2592000 -noout -in "$out/cert.pem" >/dev/null &&
   openssl verify -CAfile "$ca/root.pem" "$out/cert.pem" >/dev/null; then
    exit 0
fi
# Reuse the server key so replacing the leaf is a single atomic operation.
if [ ! -f "$out/key.pem" ]; then
    openssl ecparam -name prime256v1 -genkey -noout -out "$out/key.pem"
fi
openssl req -new -sha256 -key "$out/key.pem" -subj "/CN=$name" -out "$work/request.pem"
cat > "$work/ext" <<CONFIG
basicConstraints=critical,CA:FALSE
subjectAltName=DNS:$name
keyUsage=critical,digitalSignature
extendedKeyUsage=serverAuth
CONFIG
openssl x509 -req -sha256 -days 397 -in "$work/request.pem" -CA "$ca/root.pem" \
    -CAkey "$ca/root.key" -set_serial "0x$(openssl rand -hex 16)" \
    -extfile "$work/ext" -out "$work/cert.pem"
openssl verify -CAfile "$ca/root.pem" "$work/cert.pem"
mv "$work/cert.pem" "$out/cert.pem"
