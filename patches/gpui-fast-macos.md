# GPUI Fast macOS 0.1.10 overlay idle memory

Composition allocates the transparent overlay renderer on its first visible
scene. With native content present, dismissal clears that layer and shrinks its
drawable to one pixel until it is needed again. When only the two standard GPUI
surfaces remain and their paint order permits it, the base renderer draws the
whole frame and releases the overlay renderer. Upstream licenses are retained.
