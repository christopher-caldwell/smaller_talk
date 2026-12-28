# Mobile development and certificate recovery

For a phone owner, start with [Use Smaller Talk on your iPhone](mobile-setup.md). This guide covers source builds, isolated tests and recovery. [The feasibility review](mobile-access.md) records earlier experiments and future work. Phones pair read-only. **Allow chat control** on the Mac lets one paired phone send and manage chats through `/api/control/*`, which drives the same application services as the desktop (`crates/application/src/remote.rs`). The phone can select Supervised access or a mode allowed by the Mac’s provider settings. Use `/compact` in an idle chat with an established provider session. The phone can decline requests that require the Mac, including forms, links and secret questions. Manage extensions and select skills on the Mac.

## Pick one host

| Goal | Run | Where state lives |
| --- | --- | --- |
| Read personal chats | A Mac build with **Settings → Mobile Access** | The app’s data folder |
| Exercise the real settings UI in isolation | A source build with a fresh `SMALLER_TALK_DATA_DIR` | That separate folder |
| Test the phone UI with scripted replies | The Rust demo below | Separate test chats, certificate and pairings |

A merge changes the source. It doesn’t upgrade an installed app, move a test pairing, or publish a DMG. If Mobile Access is missing, check which build is running.

**Give each host its own port and data folder.** Browser cookies belong to the hostname across ports, so a server on a configured port other than 8443 adds the port to its session cookie name and leaves the app’s pairing alone. Keep unrelated HTTPS services off the same hostname. Different data folders can produce identically named roots with different fingerprints. Use one test root at a time and [remove it](mobile-setup.md#remove-the-test-setup) before switching. Never copy the demo’s keys or device list to the regular app.

## Build and serve

The Rust desktop app serves the reader and API from the same HTTPS origin. The checked-in bundle lets Cargo and the DMG build run without Node. For frontend work, use Node 22.23.5 and pnpm 12.23.0 as the tested combination. The package pins pnpm. Run from `crates/mobile/web/`.

```sh
pnpm install --frozen-lockfile
pnpm format
pnpm lint
pnpm build
```

- Edit React and TypeScript under `src/`. The Vite plugin generates `src/routeTree.gen.ts`. After adding or renaming routes, run `pnpm dev` once to generate the tree before the type check, then stop it. Vite alone has no pairing or chat API.
- `pnpm build` runs the type check and replaces the contents of `../assets/`. Keep only generated `index.html`, `app.css` and `app.js` there. Commit these files, the route tree and source together. Commit `pnpm-lock.yaml` for dependency changes. Never edit minified output by hand.
- Rebuild and restart the serving executable after an asset change. A browser refresh alone cannot replace embedded files. Use [the normal Rust setup and checks](development.md) from the repository root.

For a new, isolated desktop workspace, first follow the [Mac prerequisites](development.md). In one shell at the repository root, use a fresh directory. The regular source build otherwise opens the installed app’s data.

```sh
export SMALLER_TALK_DATA_DIR="$(mktemp -d "$TMPDIR/smaller-talk-phone.XXXXXX")"
just db-setup
just run
```

A fresh workspace starts empty. Use the [phone setup guide](mobile-setup.md) to exercise the Mac controls. Keep the same directory for repeat runs. Quit the isolated app and unset the variable or close that shell before returning to your usual data. Temporary directories can disappear. Remove the test profile when done.

## Scripted demo

The demo saves test chats separately and uses a scripted provider. Prepare its certificate once on a trusted LAN. Port 8444 lets the installed app keep serving on 8443.

```sh
just deps
python3 scripts/mobile_setup.py --data-dir .dev/phone/demo --ca-dir .dev/phone/ca --port 8444
scripts/phone_demo.sh .dev/phone/demo/mobile
```

1. On your phone, open the address printed in Terminal. Install and trust the demo's public root certificate once if needed. [Certificate setup](mobile-setup.md#2-install-it-then-turn-on-full-trust)
2. Enter the code printed in Terminal. Then type the four digits shown on your phone into the same Terminal window. That confirmation grants chat control for the test phone. Type `pair` if you need a fresh code.
3. Send `question`, `permission`, `link`, `plan` (in Plan mode), `slow` (to queue, steer and stop), or `fail` to try the scripted flows.
4. Type **`update`** in the demo Terminal. The launcher rebuilds and reopens the same demo. Reload the phone page when the address appears. The address, certificate, pairing, and saved chats carry over. Files attached to an unsent draft may need reattaching after an update.

Type `readonly` to withdraw control, `revoke` to remove demo pairings, or `quit` to stop the demo. The saved chats and file attachments are under the demo's `mobile/demo-data` directory.

## Certificate and session files

The default app folder is `~/Library/Application Support/SmallerTalk/`. A custom `SMALLER_TALK_DATA_DIR` replaces it. Paths below are relative to that folder. Finder’s **Go → Go to Folder** accepts the full path.

| File | Purpose and handling |
| --- | --- |
| `mobile/AirDrop/Smaller Talk.cer` | Public root copy revealed by **Show certificate**. This is the only managed file to AirDrop. |
| `mobile/authority/root.key` | Private signing key. Anyone with it can issue certificates under this root. Keep it on the Mac and protect any backup. |
| `mobile/authority/root.pem`, `root.cer`, `hostname` | Public root in two encodings and the name bound to this setup. Keep the directory intact. |
| `mobile/key.pem`, `mobile/cert.pem` | Private server key and the signed server certificate. The server presents the certificate. Neither file goes on the phone. |
| `mobile/config.json` | Hostname, address, port, certificate and key paths, and managed flag. Leave managed configuration to the app. |
| `mobile/devices.json` | Approved devices, session verifiers and expiry times. Protect it like account data. The browser stores its own secure cookie. |

The certificate authenticates the Mac. Pairing authorizes an individual browser. Removing one does not remove the other. **Approve** lasts 30 days. **Approve & remember** extends a still-valid session on a successful stream open, at most once per day. A new private browsing session or a different browser may need its own pairing. At most eight devices can be paired.

### Git and backups

Keep local tests under ignored `.dev/`. The repository also ignores certificate and key extensions, managed state and temporary pairing files. Ignore rules do not encrypt files, cover every custom path or untrack existing files. Never force-add generated credentials, screenshots containing codes, probe logs, browser profiles or real chat data.

From the repository root, the first command should print matching ignore rules. The second should print **nothing**. Review the staged names before committing.

```sh
git check-ignore -v .dev/phone/ca/root.key sample/mobile/key.pem sample/mobile/devices.json
git ls-files -- '*.pem' '*.key' '*.cer' '*.crt' '*.der' '*.p12' '*.pfx' '*.mobileconfig' '*/mobile/devices.json' '*/mobile/config.json'
git diff --cached --name-only
```

Keep backups encrypted. Restoring an old device list can bring back revoked access. Before launching a restored copy, set its `mobile/devices.json` aside outside the data folder and pair browsers again. If a private key reached Git, a shared folder or another person, assume it was copied. Stop serving, remove trust on all phones and replace the entire setup. Removing the file from a later commit cannot undo exposure.

## Certificate recovery

**Address change only.** Managed setup uses the lowercased Mac local hostname plus `.local`, the IPv4 address of the Mac’s Wi-Fi interface, and port 8443. Startup reuses the stored address. A missing address or changed netmask stops service. Turn the switch off and on to accept a new address on trusted Wi-Fi. A different Wi-Fi network can reuse the same address and mask. Turn access off before leaving a trusted LAN. Check local network permission, firewall, client isolation and local hostname resolution if the phone cannot connect. Do not substitute an IP address for the certificate’s DNS name.

**Warning or unknown root.** Stop before pairing. Confirm the exact hostname, iPhone full trust setting and device clocks. Compare the SHA-256 fingerprint against the certificate details on the phone if available. If two profiles have the same name and you cannot distinguish them, remove the obsolete Smaller Talk test profiles you installed and send a fresh copy from the intended Mac. Never remove unrelated or organization-managed profiles.

For a managed setup, these checks show public certificate information and verify the server using the local root. Run in a single shell on the Mac. A successful Mac check cannot establish what the iPhone trusts.

```sh
mobile="${SMALLER_TALK_DATA_DIR:-$HOME/Library/Application Support/SmallerTalk}/mobile"
openssl x509 -inform DER -in "$mobile/AirDrop/Smaller Talk.cer" -noout -subject -dates -fingerprint -sha256
openssl x509 -in "$mobile/cert.pem" -noout -subject -issuer -dates
curl --fail --cacert "$mobile/authority/root.pem" "https://$(cat "$mobile/authority/hostname"):8443/api/health"
```

**Renewal.** The managed Mac checks at enable, startup when enabled and daily while serving. It reissues the 397-day server certificate when 30 days or less remain. The same trusted root normally needs no phone changes. The root itself lasts 730 days and requires replacement. A missing signing key can prevent renewal.

**Reset for an expired root, changed local hostname, lost keys or compromise.**

1. Turn off Mobile Access. Quit all copies using this data folder. Remove the old Smaller Talk profile from each phone. Do this even if a pairing has expired.
2. In Finder, open the correct data folder. Move **only the `mobile` subfolder** to a private location outside the project and app data. This resets every pairing and the local identity. Leave chats, attachments and the rest of the data folder in place. Quitting first clears the in-memory device cache.
3. Reopen the Mac app and enable Mobile Access. Send the new public certificate, install it, enable full trust and pair again. Confirm a warning-free page and working revocation. Do not restore old keys or device records into the new setup.

**Manual configurations.** The standalone script writes a manual config and keeps its authority in `--ca-dir` (default `~/.config/smaller-talk/mobile-ca`). Always pass explicit isolated directories for demos. Rerun with the same directories and hostname for address changes or server renewal, then restart the listener. A new hostname or expired root requires a fresh authority and mobile folder. To switch to automatic setup, follow the reset steps above and retire the separate manual authority too.
