/*
 * SPDX-License-Identifier: GPL-3.0-or-later
 *
 * Minimal C bridge between anyka-sdk's Rust AAC wrapper and the vendored
 * Apache-2.0 vo-aacenc fixed-point encoder.
 */

#include <stddef.h>
#include <stdint.h>
#include <limits.h>
#include <stdlib.h>
#include <string.h>

#include "aac_shim.h"
#include "cmnMemory.h"
#include "voAAC.h"

typedef struct AnykaAacEncoder {
    VO_AUDIO_CODECAPI api;
    VO_HANDLE handle;
} AnykaAacEncoder;

/*
 * cmnMemAlloc reports success when malloc fails, and the library then clears
 * the null buffer. Report the failure so that initialization fails cleanly.
 */
static VO_U32 checked_alloc(VO_S32 id, VO_MEM_INFO *info)
{
    VO_U32 error = cmnMemAlloc(id, info);

    if (error == VO_ERR_NONE && info->VBuffer == NULL) {
        return VO_ERR_OUTOF_MEMORY;
    }
    return error;
}

/*
 * vo-aacenc stores this pointer for the encoder's whole lifetime. The upstream
 * aac-enc example puts the table on the stack; a static table keeps it valid
 * after this shim returns.
 */
static VO_MEM_OPERATOR g_mem_operator = {
    checked_alloc,
    cmnMemFree,
    cmnMemSet,
    cmnMemCopy,
    cmnMemCheck,
    cmnMemCompare,
    cmnMemMove,
};

void *anyka_aac_new(uint32_t sample_rate,
                    uint32_t channels,
                    uint32_t bitrate_bps,
                    uint32_t *error_out)
{
    AnykaAacEncoder *encoder;
    VO_CODEC_INIT_USERDATA user_data;
    AACENC_PARAM params;
    VO_S32 api_error;
    uint32_t error;

    if (error_out == NULL) {
        return NULL;
    }
    *error_out = VO_ERR_NONE;

    encoder = calloc(1, sizeof(*encoder));
    if (encoder == NULL) {
        *error_out = VO_ERR_OUTOF_MEMORY;
        return NULL;
    }

    api_error = voGetAACEncAPI(&encoder->api);
    if (api_error != VO_ERR_NONE) {
        free(encoder);
        *error_out = (uint32_t)api_error;
        return NULL;
    }

    memset(&user_data, 0, sizeof(user_data));
    user_data.memflag = VO_IMF_USERMEMOPERATOR;
    user_data.memData = &g_mem_operator;

    error = encoder->api.Init(&encoder->handle, VO_AUDIO_CodingAAC, &user_data);
    if (error != VO_ERR_NONE) {
        free(encoder);
        *error_out = error;
        return NULL;
    }

    memset(&params, 0, sizeof(params));
    params.sampleRate = (int)sample_rate;
    params.bitRate = (int)(bitrate_bps > (uint32_t)INT_MAX
                               ? (uint32_t)INT_MAX
                               : bitrate_bps);
    params.nChannels = (short)channels;
    /*
     * Always emit a raw AAC access unit. Rust owns ADTS framing, so Raw and
     * Adts modes have identical payloads.
     */
    params.adtsUsed = 0;

    error = encoder->api.SetParam(encoder->handle, VO_PID_AAC_ENCPARAM, &params);
    if (error != VO_ERR_NONE) {
        encoder->api.Uninit(encoder->handle);
        free(encoder);
        *error_out = error;
        return NULL;
    }

    return encoder;
}

uint32_t anyka_aac_encode(void *raw_encoder,
                          const int16_t *pcm,
                          size_t samples,
                          uint8_t *output,
                          size_t output_capacity,
                          uint32_t *output_length)
{
    AnykaAacEncoder *encoder = (AnykaAacEncoder *)raw_encoder;
    VO_CODECBUFFER input;
    VO_CODECBUFFER encoded;
    VO_AUDIO_OUTPUTINFO info;
    uint32_t error;

    if (encoder == NULL || pcm == NULL || output == NULL ||
        output_length == NULL) {
        return VO_ERR_INVALID_ARG;
    }
    *output_length = 0;

    memset(&input, 0, sizeof(input));
    input.Buffer = (VO_PBYTE)pcm;
    input.Length = (VO_U32)(samples * sizeof(int16_t));

    memset(&encoded, 0, sizeof(encoded));
    encoded.Buffer = output;
    encoded.Length = (VO_U32)output_capacity;

    memset(&info, 0, sizeof(info));

    error = encoder->api.SetInputData(encoder->handle, &input);
    if (error != VO_ERR_NONE) {
        return error;
    }
    error = encoder->api.GetOutputData(encoder->handle, &encoded, &info);
    if (error != VO_ERR_NONE) {
        return error;
    }

    *output_length = encoded.Length;
    return VO_ERR_NONE;
}

void anyka_aac_free(void *raw_encoder)
{
    AnykaAacEncoder *encoder = (AnykaAacEncoder *)raw_encoder;

    if (encoder == NULL) {
        return;
    }
    if (encoder->handle != NULL) {
        encoder->api.Uninit(encoder->handle);
    }
    free(encoder);
}
