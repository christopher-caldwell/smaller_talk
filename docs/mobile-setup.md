# Read chats on your phone (prototype)

A paired iPhone can read the chats on your Mac over your own network. It cannot send,
approve, stop or change anything. It is off by default.

A paired phone can read every unarchived chat, including anything sensitive in one. Removing
the phone stops further reads; it cannot erase what the phone has already shown. Live text is
shown unformatted until the reply is saved.

## Set up once

1. In the repository, create a certificate for this Mac on this network:

   ```sh
   python3 scripts/mobile_setup.py
   ```

   It writes `mobile/config.json` and the server certificate into the app's data folder, and a
   private root into `~/.config/smaller-talk/mobile-ca/`. The root can only vouch for this
   Mac's `.local` name. Keep `root.key` private; the app never reads it.
2. Send **only** `~/.config/smaller-talk/mobile-ca/root.cer` to the phone with AirDrop.
3. On the phone open Settings, choose **Profile Downloaded** and install it. Then open
   **General, About, Certificate Trust Settings** and turn the root on
   ([Apple's guide](https://support.apple.com/en-us/102390)).
4. In Smaller Talk open **Settings, Mobile Access** and turn it on. Allow the connection if
   macOS asks.

## Pair

Choose **Pair a phone**, open the address shown in Safari, and type the code. Approve on the
Mac only if both screens show the same four digits. A pairing lasts 30 days. **Remove** ends
it at once.

The login cookie is shared by every HTTPS service on the same hostname, whatever its port.
Do not serve anything else over HTTPS from this Mac's `.local` name.

## When it does not connect

| What you see | What to do |
| --- | --- |
| Safari warns about the certificate | Do not continue past it. Check the root is installed and trusted, and that the address matches the one on the Mac. |
| The page does not load | Use the same Wi-Fi, not a guest network. Check the macOS firewall and that the setting is on. |
| "This Mac no longer has the address" or "The network changed" | Run the setup script again, then turn the setting off and on. |
| "Reconnecting…" | The Mac is asleep, the app is closed, or the network dropped. It catches up by itself. |

## Renew or remove

Run the setup script again within 397 days to renew the server certificate; the phone needs
no change. The root lasts two years.

To remove: turn the setting off, delete the profile on the phone under **General, VPN &
Device Management**, then delete the `mobile` folder in the data folder and
`~/.config/smaller-talk/mobile-ca/`.

## Try it with synthetic data

The demo serves throwaway chats and a scripted provider, and reads none of yours.

```sh
python3 scripts/mobile_setup.py --data-dir .dev/mobile92/demo
```

```sh
cargo run -p smaller-talk-mobile --example demo -- .dev/mobile92/demo/mobile
```

Type `help` for commands: pairing, a streamed reply, a question, revocation and restart.
