/*
 * SPDX-License-Identifier: GPL-3.0-or-later
 *
 * C bridge between anyka-sdk's Rust AAC wrapper and the vendored vo-aacenc.
 */

#ifndef ANYKA_AAC_SHIM_H
#define ANYKA_AAC_SHIM_H

#include <stddef.h>
#include <stdint.h>

void *anyka_aac_new(uint32_t sample_rate,
                    uint32_t channels,
                    uint32_t bitrate_bps,
                    uint32_t *error_out);

uint32_t anyka_aac_encode(void *encoder,
                          const int16_t *pcm,
                          size_t samples,
                          uint8_t *output,
                          size_t output_capacity,
                          uint32_t *output_length);

void anyka_aac_free(void *encoder);

#endif
