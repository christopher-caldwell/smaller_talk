#include "c-api.h"

// Implemented in Rust (src/phonemes.rs). Failures return NULL; release results with st_g2p_release.
char *st_g2p_phonemize(int speaker, const char *text);
void st_g2p_release(char *text);
void st_g2p_unload(void);
