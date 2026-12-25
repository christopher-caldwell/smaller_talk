# Use Smaller Talk on your iPhone

Keep the Mac awake with Smaller Talk open. Use the same trusted Wi-Fi on both devices. A paired phone can read **all unarchived chats**, including sensitive messages. It cannot send messages, approve requests or stop work unless you choose **Allow chat control** beside it on the Mac. A phone with control can also start and delete chats, so allow only your own. **Make read-only** withdraws it.

If **Mobile Access** is missing, you need a Mac build that includes it. Merging the code doesn’t update an installed app.

**Already paired?** Open your bookmark in the same browser. If you’re moving from the demo to the regular app, [remove the test setup](#remove-the-test-setup) first.

## One-time setup

### 1. Send the certificate from your Mac

1. In Smaller Talk, open **Settings → Mobile Access**. Turn on **Use chats on a paired phone**. Allow local connections if macOS asks.
2. Click **Show certificate**. In Finder, select **Smaller Talk.cer** and choose **Share → AirDrop**. Select your iPhone.
3. Accept the file on your iPhone. Send only that file. Never send a key or the whole folder.

### 2. Install it, then turn on full trust

The certificate helps your iPhone recognize your Mac. **Installing it doesn’t turn on trust.** Both steps are required.

1. Open **Settings → Profile Downloaded → Install**. Enter your iPhone passcode if asked and finish the prompts. If the profile disappeared, AirDrop it again.
2. Open **Settings → General → About**. Scroll down to **Certificate Trust Settings**.
3. Under **Enable Full Trust for Root Certificates**, turn on **Smaller Talk local root for …** matching your Mac. Confirm.

Trust applies across your iPhone. Only trust the certificate you just sent from your own Mac. If you’re unsure which one it is, stop. Apple has screenshots for [installation](https://support.apple.com/en-us/102400) and [full trust](https://support.apple.com/en-us/102390).

### 3. Pair your browser

1. In a regular Chrome or Safari tab on your iPhone, open the **exact address** shown on the Mac. It looks like `https://my-mac.local:8443`. Keep the colon before `8443`.
2. **Security warning? Stop.** Check the address and the full trust switch. Close the tab and try again. Don’t bypass the warning.
3. Choose **Pair a phone** on the Mac. Enter the **8-digit code** on your phone within two minutes. Tap **Continue**.
4. Compare the **4-digit number** on both screens. If they match, choose **Approve & remember** on the Mac for your own phone. Otherwise choose **Decline**.
5. Bookmark the chat list. Tap a chat to read it and **‹ Chats** to return.

## Everyday use

- **Asked to pair again?** Repeat step 3. Remembered access lasts 30 days and renews with use. **Approve** alone expires after 30 days. Switching browsers or clearing cookies also requires pairing again.
- **Can’t connect?** Check the Mac is awake, the app is open and both devices are on the same Wi-Fi. Avoid guest Wi-Fi. After changing networks, turn Mobile Access off and back on at home.
- **Pause access** by turning Mobile Access off. Pairings stay saved.
- **Lost phone?** Choose **Remove** beside it on the Mac immediately. If unsure, remove all paired phones. This blocks future access.

## Remove the test setup

1. In the test app on your Mac, remove the phone, turn Mobile Access off and quit. For the terminal demo, type `revoke`, then `quit`.
2. On iPhone, turn off trust for that root. Go to **Settings → General → VPN & Device Management**, select the Smaller Talk test profile and tap **Remove Profile**. [Apple’s removal guide](https://support.apple.com/guide/iphone/install-or-remove-configuration-profiles-iph6c493b19/ios)
3. For the regular app, start at step 1 with its own certificate. Two copies can show the same Mac name but use different certificates.

Normal updates keep the same setup. If the root expires after two years, you rename the Mac or a warning persists, see [certificate recovery](mobile-development.md#certificate-recovery).
