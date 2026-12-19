# GPUI Fast 0.1.10 transcript memory controls

The published GPUI Fast core carries these local memory controls.

- The arena trims high-water chunks and drop-list capacity after dropping
  allocations. Nested scopes keep live outer-frame allocations.
- Cleared element-state containers trim excess capacity based on recent usage.
- Shaped and wrapped lines store four decoration runs inline. More complex
  lines can still grow on the heap.

Fast retains layout nodes, measurements, and stable IDs across frames. List
rows can linger for up to 240 frames. Resetting the whole Taffy tree at a frame
boundary would invalidate IDs still in use. Fast's dense bounds tables also
invalidate by epoch while keeping their backing allocation. The previous tree
reset and bounds-map capacity limits do not carry over to this layout engine.

The desktop's arena and line-size regressions exercise the active source and
types. Repeated history playback checks whether the closed-history footprint
grows across runs. Upstream licenses are retained.
