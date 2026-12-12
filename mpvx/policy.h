#pragma once
#include <stdint.h>
uint32_t mpvx_delay_ms(uint32_t attempt, uint32_t entropy, int64_t after);
double mpvx_rebuffer(double base, double previous, double elapsed);
int32_t mpvx_budget(uint64_t rate, double buffered, int32_t current, double speed, int32_t stalled);
