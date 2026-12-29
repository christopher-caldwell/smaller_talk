# GPUI Fast macOS 0.1.10 overlay idle memory

Composition allocates the transparent overlay renderer on its first visible
scene. With native content present, dismissal clears that layer and shrinks its
drawable to one pixel until it is needed again. When only the two standard GPUI
surfaces remain and their paint order permits it, the base renderer draws the
whole frame and releases the overlay renderer. Upstream licenses are retained.

## Native keyboard focus

When a child view owns keyboard focus, GPUI delegates function-key events to
NSView. Otherwise AppKit can insert U+001C and U+001D into WebKit through
GPUI’s input context before WebKit handles Left and Right. Keep ordinary
GPUI key handling for the composer. See the [panel regression check](../docs/extensions.md).

With a native child focused, plain Command-V, X, C and A go to the native
responder for paste, cut, copy and select all. The chat composer keeps
its normal key handling when it has focus.

## Divider drags across native views

AppKit delivers left drags to the view that received the press. When GPUI
owns the press, crossing a native view must not mark that drag as already
delivered. Preserve native tracking for presses that started inside WebKit.
