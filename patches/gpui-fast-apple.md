# GPUI Fast Apple 0.1.10 Metal layers

The base and overlay renderers share the two-drawable layer configuration.
Both Display P3 setup and copying the base layer's color space to the overlay
use typed objc2 bindings. The bindings preserve Objective-C encoding checks
when opening a composed window in a debug build. Upstream licenses are retained.
