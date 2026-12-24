"""Create the certificate and config for mobile access on this network.

The root's private key stays in --ca-dir, away from anything the app serves. The phone needs
only the public root.cer. Reuse the same directories for an address change or renewal.
A new hostname or expired root requires fresh directories and a new phone profile.
See docs/mobile-development.md. Normal desktop setup uses Settings → Mobile Access.
"""

import argparse
import json
import os
from pathlib import Path
import re
import subprocess


def output(*args):
    return subprocess.check_output(args, text=True).strip()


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
    config = mobile / "config.json"
    if config.exists() and json.loads(config.read_text()).get("managed"):
        raise SystemExit("This setup is managed in Mobile Access. Use a separate --data-dir for a demo.")
    created = not (args.ca_dir / "root.pem").exists()
    subprocess.run(
        ["/bin/sh", Path(__file__).with_name("mobile_certificate.sh"),
         args.ca_dir.resolve(), mobile.resolve(), hostname],
        check=True,
    )
    config.write_text(json.dumps({
        "hostname": hostname, "address": address, "port": args.port,
        "certificate": "cert.pem", "key": "key.pem",
    }, indent=2) + "\n")

    print(f"Listening address: https://{hostname}:{args.port} on {address}")
    print(f"Config and server certificate: {mobile}")
    if created:
        print(f"New root. Install {args.ca_dir / 'root.cer'} on the phone, then trust it.")
    else:
        print("Checked the server certificate. The phone's root is unchanged.")


if __name__ == "__main__":
    main()
