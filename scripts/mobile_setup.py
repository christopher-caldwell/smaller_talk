"""Create the certificate and config for mobile access on this network.

The root's private key stays in --ca-dir, away from anything the app serves. The phone needs
only the public root.cer. Run again after the Mac's address or name changes, or to renew.
"""

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

OPENSSL = "/usr/bin/openssl"
ROOT_DAYS = 730
# iOS rejects longer-lived server certificates.
LEAF_DAYS = 397


def output(*args):
    return subprocess.check_output(args, text=True).strip()


def openssl(*args):
    subprocess.run([OPENSSL, *map(str, args)], check=True, capture_output=True)


def key(path):
    openssl("ecparam", "-name", "prime256v1", "-genkey", "-noout", "-out", path)


def root(ca, hostname):
    """A root that can vouch for this one name and no address."""
    if (ca / "root.pem").exists():
        if (ca / "hostname").read_text().strip() != hostname:
            raise SystemExit(f"{ca} was made for another name. Use a new --ca-dir.")
        return False
    config = ca / "root.cnf"
    config.write_text(
        "[req]\ndistinguished_name=dn\nprompt=no\nx509_extensions=ext\n"
        f"[dn]\nCN=Smaller Talk local root for {hostname}\n"
        "[ext]\nbasicConstraints=critical,CA:TRUE,pathlen:0\n"
        "keyUsage=critical,keyCertSign\nsubjectKeyIdentifier=hash\n"
        f"nameConstraints=critical,permitted;DNS:{hostname},"
        "excluded;IP:0.0.0.0/0.0.0.0,excluded;IP:0:0:0:0:0:0:0:0/0:0:0:0:0:0:0:0\n"
    )
    key(ca / "root.key")
    openssl("req", "-x509", "-new", "-sha256", "-days", ROOT_DAYS, "-key", ca / "root.key",
            "-config", config, "-out", ca / "root.pem")
    (ca / "hostname").write_text(hostname + "\n")
    return True


def leaf(ca, out, hostname):
    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp)
        key(out / "key.pem")
        openssl("req", "-new", "-sha256", "-key", out / "key.pem", "-subj", f"/CN={hostname}",
                "-out", work / "request.pem")
        (work / "ext").write_text(
            f"basicConstraints=critical,CA:FALSE\nsubjectAltName=DNS:{hostname}\n"
            "keyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\n"
        )
        openssl("x509", "-req", "-sha256", "-days", LEAF_DAYS, "-in", work / "request.pem",
                "-CA", ca / "root.pem", "-CAkey", ca / "root.key",
                "-set_serial", "0x" + os.urandom(16).hex(), "-extfile", work / "ext",
                "-out", out / "cert.pem")
    openssl("verify", "-CAfile", ca / "root.pem", out / "cert.pem")


def main():
    home = Path.home()
    data = os.environ.get("SMALLER_TALK_DATA_DIR") or home / "Library/Application Support/SmallerTalk"
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--data-dir", type=Path, default=Path(data), help="the app's data folder")
    parser.add_argument("--ca-dir", type=Path, default=home / ".config/smaller-talk/mobile-ca")
    parser.add_argument("--hostname", help="default: this Mac's .local name")
    parser.add_argument("--address", help="default: the address of en0")
    parser.add_argument("--port", type=int, default=8443)
    args = parser.parse_args()
    hostname = args.hostname or output("/usr/sbin/scutil", "--get", "LocalHostName") + ".local"
    hostname = hostname.lower()
    if not re.fullmatch(r"[a-z0-9.-]+", hostname):
        raise SystemExit("The hostname may hold letters, digits, dots and hyphens.")
    address = args.address or output("/usr/sbin/ipconfig", "getifaddr", "en0")

    os.umask(0o077)
    args.ca_dir.mkdir(parents=True, exist_ok=True)
    mobile = args.data_dir / "mobile"
    mobile.mkdir(parents=True, exist_ok=True)
    created = root(args.ca_dir, hostname)
    leaf(args.ca_dir, mobile, hostname)
    openssl("x509", "-in", args.ca_dir / "root.pem", "-outform", "DER",
            "-out", args.ca_dir / "root.cer")
    (mobile / "config.json").write_text(json.dumps({
        "hostname": hostname, "address": address, "port": args.port,
        "certificate": "cert.pem", "key": "key.pem",
    }, indent=2) + "\n")

    print(f"Listening address: https://{hostname}:{args.port} on {address}")
    print(f"Config and server certificate: {mobile}")
    if created:
        print(f"New root. Install {args.ca_dir / 'root.cer'} on the phone, then trust it.")
    else:
        print("Renewed the server certificate. The phone's root is unchanged.")


if __name__ == "__main__":
    main()
