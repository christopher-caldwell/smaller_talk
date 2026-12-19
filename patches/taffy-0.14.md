# Taffy 0.14.0 context cleanup

Clearing the tree or removing a node releases the affected measurement
contexts. Those contexts can own captured text layouts. The desktop's
`layout_context` regression links the same patched Taffy as GPUI Fast and
checks both paths. The upstream MIT license is retained.
