# Read chats on your phone (prototype)

A paired iPhone can read the chats on your Mac over your own network. It cannot send,
approve, stop or change anything. It is off by default.

A paired phone can read every unarchived chat, including anything sensitive in one. Removing
the phone stops further reads; it cannot erase what the phone has already shown. Live text is
shown unformatted until the reply is saved.

## First connection

1. On the Mac, turn on **Settings → Mobile Access**. Allow local connections
   if macOS asks. On a fresh setup the app creates the certificates for this
   Mac’s local name and Wi-Fi address.
2. Click **Show certificate**. AirDrop only **Smaller Talk.cer** from the
   Finder window to your iPhone. Never send a private key.
3. On the iPhone, install **Settings → Profile Downloaded**. Then enable the
   matching Smaller Talk root under **Settings → General → About → Certificate
   Trust Settings**. [Apple explains this separate trust step](https://support.apple.com/en-us/102390).
   Only trust a certificate you received directly from your own Mac.
4. Choose **Pair a phone** on the Mac. Open the displayed HTTPS address in
   your phone’s browser on the same Wi-Fi and enter the code. Check that both screens
   show the same four digits before approving.

For your own phone choose **Approve & remember**. Bookmark the address in
the browser you paired. Next time, open the bookmark while Smaller Talk is running. The Mac
extends the 30-day session when a live view opens, at most once a day. If
the session expires or your browser loses the cookie, pair again. The certificate
can stay installed. Use **Approve** for a fixed 30 days instead.

Choose **Remove** on the Mac to revoke access immediately. If you lose the
phone, remove it even if the expiry date is near. A remembered session can
keep renewing while someone uses it.

The login cookie is shared by every HTTPS service on the same hostname, whatever its port.
Do not serve anything else over HTTPS from this Mac's `.local` name.

## When it does not connect

| What you see | What to do |
| --- | --- |
| The browser warns about the certificate | Do not continue past it. Check the root is installed and trusted, and that the address matches the one on the Mac. |
| The page does not load | Use the same Wi-Fi, not a guest network. Check the macOS firewall and that the setting is on. |
| "This Mac no longer has the address" or "The network changed" | On a trusted network, turn Mobile Access off and back on to confirm the new address. For manual setups, update the config first. |
| "Reconnecting…" | The Mac is asleep, the app is closed, or the network dropped. It catches up by itself. |

## Renewal and removal

The Mac checks its server certificate at startup and daily while enabled.
It renews within 30 days of expiry under the same root. No iPhone step is
needed for that renewal. The root itself lasts two years.

When the root expires or you rename the Mac, turn Mobile Access off, remove
the old profile under **Settings → General → VPN & Device Management**, and
move the app’s `mobile` folder out of its data directory. This resets all
pairings. Repeat the first connection steps. To stop using the feature,
leave it off and remove the profile.

Existing manual configurations stay manual. They continue to use the
original setup script and CA directory. To switch to automatic setup, use
the reset steps above. The demo uses a separate test root and pairing.

## Try it with synthetic data

The demo serves throwaway chats and a scripted provider, and reads none of yours.

```sh
python3 scripts/mobile_setup.py --data-dir .dev/mobile92/demo --ca-dir .dev/mobile92/demo-ca
```

```sh
cargo run -p smaller-talk-mobile --example demo -- .dev/mobile92/demo/mobile
```

AirDrop only `.dev/mobile92/demo-ca/root.cer`. Type `help` in the demo for commands. Remove the test profile afterward.

## Building the phone UI

The Mac embeds the production files in `crates/mobile/assets`. Cargo builds
use the checked-in files directly. To change the React UI, work in
`crates/mobile/web` and run these commands there.

```sh
pnpm install --frozen-lockfile
pnpm lint
pnpm build
```

Commit the generated route tree and assets alongside the source. Rebuild the
desktop app or demo to test with the Mac’s HTTPS service. Vite alone does
not provide the session, pairing or live chat endpoints.
