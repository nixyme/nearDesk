#ifndef FFMPEG_RAM_FFI_H
#define FFMPEG_RAM_FFI_H

#include <stdint.h>

#define AV_NUM_DATA_POINTERS 8

typedef void (*RamDecodeCallback)(const void *obj, int width, int height,
                                  int pixfmt,
                                  int linesize[AV_NUM_DATA_POINTERS],
                                  uint8_t *data[AV_NUM_DATA_POINTERS], int key);
typedef void (*RamEncodeCallback)(const uint8_t *data, int len, int64_t pts,
                                  int key, const void *obj);

void *ffmpeg_ram_new_encoder(const char *name, const char *mc_name, int width,
                             int height, int pixfmt, int align, int fps,
                             int gop, int rc, int quality, int kbs, int q,
                             int thread_count, int gpu, int *linesize,
                             int *offset, int *length,
                             RamEncodeCallback callback);
void *ffmpeg_ram_new_decoder(const char *name, int device_type,
                             int thread_count, RamDecodeCallback callback);
int ffmpeg_ram_encode(void *encoder, const uint8_t *data, int length,
                      const void *obj, int64_t ms);
int ffmpeg_ram_encode_idr(void *encoder, const uint8_t *data, int length,
                          const void *obj, int64_t ms);
int ffmpeg_ram_decode(void *decoder, const uint8_t *data, int length,
                      const void *obj);
#ifdef _WIN32
// Playback can choose the Windows HEVC device after seeing the stream format.
// Capability probes use ffmpeg_ram_new_decoder to validate the requested device upfront.
void *ffmpeg_ram_new_playback_decoder(const char *name, int device_type,
                                      int thread_count, RamDecodeCallback callback,
                                      int cuda_i444);
void *ffmpeg_ram_new_adapter_decoder(const char *name, int device_type,
                                    int thread_count, RamDecodeCallback callback,
                                    int64_t luid);
// Called on a new, unused playback decoder before transferring ownership.
int ffmpeg_ram_prepare_playback_device(void *decoder);
// Decode reference dependencies without GPU readback or image callbacks.
int ffmpeg_ram_decode_no_output(void *decoder, const uint8_t *data, int length);
// The callback may only borrow its image planes until it returns.
int ffmpeg_ram_decode_with_callback(void *decoder, const uint8_t *data, int length,
                                   const void *obj, RamDecodeCallback callback);
#endif
void ffmpeg_ram_free_encoder(void *encoder);
void ffmpeg_ram_free_decoder(void *decoder);
int ffmpeg_ram_get_linesize_offset_length(int pix_fmt, int width, int height,
                                          int align, int *linesize, int *offset,
                                          int *length);
int ffmpeg_ram_set_bitrate(void *encoder, int kbs);

#endif // FFMPEG_RAM_FFI_H
