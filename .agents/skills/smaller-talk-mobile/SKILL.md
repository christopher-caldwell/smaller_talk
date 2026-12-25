---
name: smaller-talk-mobile
description: Develop, build, test or troubleshoot Smaller Talk’s phone web client, local HTTPS certificates, iPhone pairing, React navigation and live updates. Use for this repository’s Mobile Access feature, including isolated phone demos.
---

# Smaller Talk mobile

Use [phone setup](../../../docs/mobile-setup.md) for owner-facing steps. Keep those answers brief. Use [mobile development](../../../docs/mobile-development.md) for exact commands, file ownership, Git checks and recovery. Run commands from the repository root unless the guide specifies the web package. The feasibility review is historical.

## Choose the right environment

- Prefer the scripted Rust demo for synthetic tests. For Mac settings, run the desktop build with an explicit isolated data directory. Without it a source build shares the installed app’s data. Identify the listener on port 8443 and its data directory before restarting anything. Preserve the owner’s running app, pairing and certificate unless a reset was requested.
- The managed desktop creates its authority on first enable. The manual demo uses separate explicit data and CA directories under ignored `.dev/`. Never silently switch authorities, reuse a test root for personal data or install a profile for the user. Check the exact displayed hostname and port. A successful curl check using a supplied root proves nothing about iPhone trust. Stop on a browser warning.
- AirDrop only the public certificate indicated in the guide. Keep keys, session material, codes, personal chat content and probe logs out of commits and external reports. Inspect filenames rather than dumping state. If a key leaks, explain the recovery steps before changing credentials.

## Trace the affected layer

- Mac controls live in `crates/desktop/src/shell/mobile.rs`. Reuse shared settings rows, captions, actions and theme. Composition starts in `crates/desktop/src/main.rs`.
- In `crates/mobile/src/`, inspect `setup.rs` and `scripts/mobile_certificate.sh` for certificates, `controller.rs` and `server.rs` for lifecycle, `access.rs` for pairing, `routes.rs` for guards and embedded assets, and `stream.rs` for SSE. Reads are open to any paired device. Every `/api/control/*` route (`control.rs`) requires the Mac-granted control right. Preserve origin checks, revocation, sanitized Markdown and one stream per visible screen.
- Under `crates/mobile/web/src/`, keep TanStack file routes small. The monitor feature owns API calls, stream lifecycle and components. Use the project’s React Playbook when available. Keep navigation outside the scrolling message pane. For missed taps, compare the actual hit target, URL, stream snapshot and rendered list. A connected socket alone does not prove navigation worked.

## Verify and hand off

Follow the guide’s frozen install, lint, build and Rust checks for the layers changed. Inspect the generated diff and rebuild the serving binary. Test the actual HTTPS origin. For navigation, alternate the arrow, label and browser Back across repeated long chats at multiple scroll positions. Check direct reload, paging and live updates. For session changes, test mismatch, approval, reconnect and removal using synthetic data. Distinguish local browser emulation from a physical phone.

Report what changed, which copy is running and whether a refresh or new pairing is needed. Retire temporary instrumentation after diagnosis. A merge does not authorize a release.
