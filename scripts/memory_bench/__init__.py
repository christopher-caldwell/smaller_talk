"""Standard-library-only macOS process memory benchmark tools."""

INTERACTIONS = ("scroll", "navigation", "resize")
OFFLINE_SUITE = ("playback", *INTERACTIONS, "browser", "commands")
