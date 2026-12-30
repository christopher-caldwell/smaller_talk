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

## Live window resize

AppKit can ask for a synchronous layer draw for each intermediate window
size. If each draw takes longer than the interval between drag events,
the window falls behind the pointer. During live resize, allow queued
geometry changes to share a draw. Keep the display link running and
GPUI dirty when skipping a synchronous request. There is no sleep.
The deadline lasts one quarter of the previous draw time, up to 5 ms.
An available left-drag event less than 8 ms old bypasses that deadline
so a window keeping up can draw every step. AppKit can also keep the
initial mouse-down event current, in which case only the deadline applies.
Ending live resize clears the deadline and requests a final display.

To check, open two side-by-side chats, one with a long formatted answer,
and open Model View beside them. Drag the left window edge quickly in
both directions across about 320 points. Stop between widths, then release
without further mouse movement. Check that the window follows the pointer,
both chats reflow, the viewer reaches its final bounds and its controls
still respond. Repeat with a slow drag, then try the internal dividers.
Only AppKit live window resizing should use the deadline.
