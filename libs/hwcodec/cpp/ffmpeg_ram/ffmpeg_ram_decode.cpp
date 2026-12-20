// https://github.com/FFmpeg/FFmpeg/blob/master/doc/examples/hw_decode.c
// https://github.com/FFmpeg/FFmpeg/blob/master/doc/examples/decode_video.c

extern "C" {
#include <libavcodec/avcodec.h>
#include <libavutil/log.h>
#include <libavutil/opt.h>
#include <libavutil/pixdesc.h>
}

#include <memory>
#include <stdbool.h>

#define LOG_MODULE "FFMPEG_RAM_DEC"
#include <log.h>
#include <util.h>

#ifdef _WIN32
#include <libavutil/hwcontext_d3d11va.h>
#endif

#include "common.h"
#include "system.h"

// #define CFG_PKG_TRACE

namespace {
typedef void (*RamDecodeCallback)(const void *obj, int width, int height,
                                  enum AVPixelFormat pixfmt,
                                  int linesize[AV_NUM_DATA_POINTERS],
                                  uint8_t *data[AV_NUM_DATA_POINTERS], int key);

class FFmpegRamDecoder {
public:
  AVCodecContext *c_ = NULL;
  AVBufferRef *hw_device_ctx_ = NULL;
  AVFrame *sw_frame_ = NULL;
  AVFrame *frame_ = NULL;
  AVPacket *pkt_ = NULL;
  bool hwaccel_ = true;
#ifdef _WIN32
  bool select_device_on_format_ = false;
  bool cuda_i444_ = false;
  std::string alternate_adapter_;

  // Resolve the probed adapter at open time. A zero LUID is the first-frame
  // recovery path, which tries a different vendor without a cached device.
  bool select_adapter(int64_t luid) {
    Microsoft::WRL::ComPtr<IDXGIFactory1> factory;
    if (device_type_ != AV_HWDEVICE_TYPE_D3D11VA ||
        FAILED(CreateDXGIFactory1(IID_PPV_ARGS(factory.GetAddressOf()))))
      return false;
    UINT primary = 0;
    for (UINT index = 0; ; ++index) {
      Microsoft::WRL::ComPtr<IDXGIAdapter1> adapter;
      if (FAILED(factory->EnumAdapters1(index, adapter.GetAddressOf())))
        return false;
      DXGI_ADAPTER_DESC1 desc{};
      if (FAILED(adapter->GetDesc1(&desc)))
        return false;
      if (index == 0)
        primary = desc.VendorId;
      if (!(desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE) &&
          (luid ? LUID(desc) == luid : desc.VendorId != primary)) {
        alternate_adapter_ = std::to_string(index);
        return true;
      }
    }
  }
#endif

  const char *adapter_name(AVHWDeviceType type) const {
#ifdef _WIN32
    if (type == AV_HWDEVICE_TYPE_D3D11VA && !alternate_adapter_.empty())
      return alternate_adapter_.c_str();
#endif
    return nullptr;
  }

  std::string name_;
  AVHWDeviceType device_type_ = AV_HWDEVICE_TYPE_NONE;
  int thread_count_ = 1;
  RamDecodeCallback callback_ = NULL;
  DataFormat data_format_;

#ifdef CFG_PKG_TRACE
  int in_ = 0;
  int out_ = 0;
#endif

  FFmpegRamDecoder(const char *name, int device_type, int thread_count,
                   RamDecodeCallback callback) {
    this->name_ = name;
    this->device_type_ = (AVHWDeviceType)device_type;
    this->thread_count_ = thread_count;
    this->callback_ = callback;
  }

  ~FFmpegRamDecoder() {}

  void free_decoder() {
    if (frame_)
      av_frame_free(&frame_);
    if (pkt_)
      av_packet_free(&pkt_);
    if (sw_frame_)
      av_frame_free(&sw_frame_);
    if (c_)
      avcodec_free_context(&c_);
    if (hw_device_ctx_)
      av_buffer_unref(&hw_device_ctx_);

    frame_ = NULL;
    pkt_ = NULL;
    sw_frame_ = NULL;
    c_ = NULL;
    hw_device_ctx_ = NULL;
  }
  int reset(bool playback) {
    if (name_.find("h264") != std::string::npos) {
      data_format_ = DataFormat::H264;
    } else if (name_.find("hevc") != std::string::npos) {
      data_format_ = DataFormat::H265;
    } else {
      LOG_ERROR(std::string("unsupported data format:") + name_);
      return -1;
    }
    free_decoder();
    const AVCodec *codec = NULL;
    hwaccel_ = device_type_ != AV_HWDEVICE_TYPE_NONE;
    int ret;
    if (!(codec = avcodec_find_decoder_by_name(name_.c_str()))) {
      LOG_ERROR(std::string("avcodec_find_decoder_by_name ") + name_ + " failed");
      return -1;
    }
    if (!(c_ = avcodec_alloc_context3(codec))) {
      LOG_ERROR(std::string("Could not allocate video codec context"));
      return -1;
    }

#ifdef _WIN32
    select_device_on_format_ = playback && data_format_ == DataFormat::H265 &&
                               device_type_ == AV_HWDEVICE_TYPE_D3D11VA;
    if (data_format_ == DataFormat::H265 &&
        device_type_ == AV_HWDEVICE_TYPE_D3D11VA) {
      c_->opaque = this;
      c_->get_format = select_hevc_format;
    }
#endif
    c_->flags |= AV_CODEC_FLAG_LOW_DELAY;
    c_->thread_count =
        device_type_ != AV_HWDEVICE_TYPE_NONE ? 1 : thread_count_;
    c_->thread_type = FF_THREAD_SLICE;

    if (name_.find("qsv") != std::string::npos) {
      if ((ret = av_opt_set(c_->priv_data, "async_depth", "1", 0)) < 0) {
        LOG_ERROR(std::string("qsv set opt async_depth 1 failed"));
        return -1;
      }
      // https://github.com/FFmpeg/FFmpeg/blob/c6364b711bad1fe2fbd90e5b2798f87080ddf5ea/libavcodec/qsvdec.c#L932
      // for disable warning
      c_->pkt_timebase = av_make_q(1, 30);
    }

    bool open_device_now = hwaccel_;
#ifdef _WIN32
    open_device_now = hwaccel_ && !select_device_on_format_;
#endif
    if (open_device_now) {
      ret =
          av_hwdevice_ctx_create(&hw_device_ctx_, device_type_, adapter_name(device_type_), NULL, 0);
      if (ret < 0) {
        LOG_ERROR(std::string("av_hwdevice_ctx_create failed, ret = ") + av_err2str(ret));
        return -1;
      }
      c_->hw_device_ctx = av_buffer_ref(hw_device_ctx_);
      if (!c_->hw_device_ctx || !check_support(hw_device_ctx_)) {
        LOG_ERROR(std::string("check_support failed"));
        return -1;
      }
    }
    if (hwaccel_) {
      if (!(sw_frame_ = av_frame_alloc())) {
        LOG_ERROR(std::string("av_frame_alloc failed"));
        return -1;
      }
    }

    if (!(pkt_ = av_packet_alloc())) {
      LOG_ERROR(std::string("av_packet_alloc failed"));
      return -1;
    }

    if (!(frame_ = av_frame_alloc())) {
      LOG_ERROR(std::string("av_frame_alloc failed"));
      return -1;
    }

    if ((ret = avcodec_open2(c_, codec, NULL)) != 0) {
      LOG_ERROR(std::string("avcodec_open2 failed, ret = ") + av_err2str(ret));
      return -1;
    }
#ifdef CFG_PKG_TRACE
    in_ = 0;
    out_ = 0;
#endif

    return 0;
  }

  int decode(const uint8_t *data, int length, const void *obj, bool output = true,
             RamDecodeCallback callback = nullptr) {
    int ret = -1;
#ifdef CFG_PKG_TRACE
    in_++;
    LOG_DEBUG(std::string("delay DI: in:") + in_ + " out:" + out_);
#endif

    if (!data || !length) {
      LOG_ERROR(std::string("illegal decode parameter"));
      return -1;
    }
    pkt_->data = (uint8_t *)data;
    pkt_->size = length;
    ret = do_decode(obj, output, callback ? callback : callback_);
    return ret;
  }

#ifdef _WIN32
  bool prepare_playback() {
    return device_type_ == AV_HWDEVICE_TYPE_D3D11VA &&
           (!select_device_on_format_ || ensure_device(device_type_)) && hw_device_ctx_;
  }
#endif

private:
#ifdef _WIN32
  // Device creation is independent of the bitstream. A speculative D3D11VA
  // device can still be replaced by CUDA when get_format sees 4:4:4.
  bool ensure_device(AVHWDeviceType type) {
    if (!hw_device_ctx_ ||
        reinterpret_cast<AVHWDeviceContext *>(hw_device_ctx_->data)->type != type) {
      AVBufferRef *device = nullptr;
      if (av_hwdevice_ctx_create(&device, type, adapter_name(type), nullptr, 0) < 0) {
        if (type == AV_HWDEVICE_TYPE_CUDA)
          cuda_i444_ = false;
        return false;
      }
      if (!check_support(device)) {
        av_buffer_unref(&device);
        return false;
      }
      av_buffer_unref(&hw_device_ctx_);
      hw_device_ctx_ = device;
    }
    return true;
  }

  // FFmpeg owns the frames reference installed by get_format and releases it
  // before each renegotiation. Keep only the decoder's reference to its device.
  bool prepare_hevc_frames(AVCodecContext *context, AVHWDeviceType type,
                           AVPixelFormat format) {
    if (!ensure_device(type))
      return false;
    AVBufferRef *frames = nullptr;
    if (avcodec_get_hw_frames_parameters(context, hw_device_ctx_, format, &frames) < 0)
      return false;
    if (av_hwframe_ctx_init(frames) < 0) {
      av_buffer_unref(&frames);
      return false;
    }
    context->hw_frames_ctx = frames;
    return true;
  }

  static AVPixelFormat select_hevc_format(AVCodecContext *context,
                                          const AVPixelFormat *formats) {
    auto *decoder = static_cast<FFmpegRamDecoder *>(context->opaque);
    bool full_chroma = false;
    bool cuda_offered = false;
    bool d3d11_offered = false;
    for (const AVPixelFormat *format = formats; *format != AV_PIX_FMT_NONE; ++format) {
      full_chroma |= *format == AV_PIX_FMT_YUV444P;
      cuda_offered |= *format == AV_PIX_FMT_CUDA;
      d3d11_offered |= *format == AV_PIX_FMT_D3D11;
    }
    // A new stream segment can change the download dimensions or plane layout.
    av_frame_unref(decoder->sw_frame_);
    if (full_chroma) {
      // D3D11 cannot download 8-bit planar 4:4:4. A driver that declines
      // CUDA can still display this segment in the offered software format.
      // A format offered by FFmpeg is not evidence of a working CUDA driver.
      // Only the default playback path with a successful 4:4:4 probe opts in.
      if (decoder->cuda_i444_ && cuda_offered &&
          decoder->prepare_hevc_frames(context, AV_HWDEVICE_TYPE_CUDA, AV_PIX_FMT_CUDA))
        return AV_PIX_FMT_CUDA;
      return AV_PIX_FMT_YUV444P;
    }
    if (decoder->select_device_on_format_ && d3d11_offered &&
        decoder->prepare_hevc_frames(context, AV_HWDEVICE_TYPE_D3D11VA, AV_PIX_FMT_D3D11))
      return AV_PIX_FMT_D3D11;
    return avcodec_default_get_format(context, formats);
  }
#endif

  int do_decode(const void *obj, bool output, RamDecodeCallback callback) {
    int ret;
    AVFrame *tmp_frame = NULL;
    bool decoded = false;

    ret = avcodec_send_packet(c_, pkt_);
    if (ret < 0) {
      LOG_ERROR(std::string("avcodec_send_packet failed, ret = ") + av_err2str(ret));
      return ret;
    }
    auto start = util::now();
    while (ret >= 0 && util::elapsed_ms(start) < ENCODE_TIMEOUT_MS) {
      if ((ret = avcodec_receive_frame(c_, frame_)) != 0) {
        if (ret != AVERROR(EAGAIN)) {
          LOG_ERROR(std::string("avcodec_receive_frame failed, ret = ") + av_err2str(ret));
        }
        goto _exit;
      }

      if (!output) {
        // Update decoder references without downloading a picture that the
        // viewer has already superseded. Drain every output before returning.
        decoded = true;
#ifdef CFG_PKG_TRACE
        out_++;
#endif
        av_frame_unref(frame_);
        continue;
      }

      // FFmpeg can return a software picture when this stream's profile is
      // unsupported by the requested hardware decoder (for example HEVC RExt).
      const AVPixFmtDescriptor *pixel_format =
          av_pix_fmt_desc_get((AVPixelFormat)frame_->format);
      if (!pixel_format) {
        LOG_ERROR(std::string("unknown decoded pixel format"));
        goto _exit;
      }
      if (hwaccel_ && (pixel_format->flags & AV_PIX_FMT_FLAG_HWACCEL)) {
        if (!frame_->hw_frames_ctx) {
          LOG_ERROR(std::string("hw_frames_ctx is NULL"));
          goto _exit;
        }
        if ((ret = av_hwframe_transfer_data(sw_frame_, frame_, 0)) < 0) {
          LOG_ERROR(std::string("av_hwframe_transfer_data failed, ret = ") +
                    av_err2str(ret));
          goto _exit;
        }

        tmp_frame = sw_frame_;
      } else {
        tmp_frame = frame_;
      }
      decoded = true;
#ifdef CFG_PKG_TRACE
      out_++;
      LOG_DEBUG(std::string("delay DO: in:") + in_ + " out:" + out_);
#endif
#if FF_API_FRAME_KEY
      int key_frame = frame_->flags & AV_FRAME_FLAG_KEY;
#else
      int key_frame = frame_->key_frame;
#endif

      callback(obj, tmp_frame->width, tmp_frame->height,
                (AVPixelFormat)tmp_frame->format, tmp_frame->linesize,
                tmp_frame->data, key_frame);
    }
  _exit:
    av_packet_unref(pkt_);
    // A decoder may retain an accepted reference until another packet arrives.
    return (decoded || (!output && ret == AVERROR(EAGAIN))) ? 0 : -1;
  }

  bool check_support(AVBufferRef *device_ref) {
#ifdef _WIN32
    if (!device_ref || !device_ref->data)
      return false;
    auto *deviceContext = reinterpret_cast<AVHWDeviceContext *>(device_ref->data);
    if (deviceContext->type == AV_HWDEVICE_TYPE_D3D11VA) {
      AVD3D11VADeviceContext *d3d11vaDeviceContext =
          (AVD3D11VADeviceContext *)deviceContext->hwctx;
      if (!d3d11vaDeviceContext) {
        LOG_ERROR(std::string("d3d11vaDeviceContext is NULL"));
        return false;
      }
      ID3D11Device *device = d3d11vaDeviceContext->device;
      if (!device) {
        LOG_ERROR(std::string("device is NULL"));
        return false;
      }
      std::unique_ptr<NativeDevice> native_ = std::make_unique<NativeDevice>();
      if (!native_) {
        LOG_ERROR(std::string("Failed to create native device"));
        return false;
      }
      if (!native_->Init(0, (ID3D11Device *)device, 0)) {
        LOG_ERROR(std::string("Failed to init native device"));
        return false;
      }
      if (!native_->support_decode(data_format_)) {
        LOG_ERROR(std::string("Failed to check support ") + name_);
        return false;
      }
      return true;
    } else {
      return true;
    }
#else
    return true;
#endif
  }
};

} // namespace

extern "C" void ffmpeg_ram_free_decoder(FFmpegRamDecoder *decoder) {
  try {
    if (!decoder)
      return;
    decoder->free_decoder();
    delete decoder;
    decoder = NULL;
  } catch (const std::exception &e) {
    LOG_ERROR(std::string("ffmpeg_ram_free_decoder exception:") + e.what());
  }
}

static FFmpegRamDecoder *new_decoder(const char *name, int device_type, int thread_count,
                                     RamDecodeCallback callback, bool playback,
                                     const int64_t *adapter = nullptr) {
  FFmpegRamDecoder *decoder = NULL;
  try {
    decoder = new FFmpegRamDecoder(name, device_type, thread_count, callback);
    if (decoder) {
#ifdef _WIN32
      if (adapter && !decoder->select_adapter(*adapter)) {
        delete decoder;
        return nullptr;
      }
#endif
      if (decoder->reset(playback) == 0) {
        return decoder;
      }
    }
  } catch (std::exception &e) {
    LOG_ERROR(std::string("new decoder exception:") + e.what());
  }
  if (decoder) {
    decoder->free_decoder();
    delete decoder;
    decoder = NULL;
  }
  return NULL;
}

extern "C" FFmpegRamDecoder *
ffmpeg_ram_new_decoder(const char *name, int device_type, int thread_count,
                       RamDecodeCallback callback) {
  return new_decoder(name, device_type, thread_count, callback, false);
}

#ifdef _WIN32
extern "C" FFmpegRamDecoder *
ffmpeg_ram_new_playback_decoder(const char *name, int device_type, int thread_count,
                                RamDecodeCallback callback, int cuda_i444) {
  auto *decoder = new_decoder(name, device_type, thread_count, callback, true);
  if (decoder)
    decoder->cuda_i444_ = cuda_i444 != 0;
  return decoder;
}

extern "C" FFmpegRamDecoder *
ffmpeg_ram_new_adapter_decoder(const char *name, int device_type, int thread_count,
                               RamDecodeCallback callback, int64_t luid) {
  return new_decoder(name, device_type, thread_count, callback, true, &luid);
}

extern "C" int ffmpeg_ram_prepare_playback_device(FFmpegRamDecoder *decoder) {
  try {
    // H.264 already opened the device in reset(). HEVC defers it until
    // get_format unless a playback worker explicitly prepares it here.
    return decoder && decoder->prepare_playback() ? HWCODEC_SUCCESS : HWCODEC_ERR_COMMON;
  } catch (const std::exception &e) {
    LOG_ERROR(std::string("prepare playback device exception: ") + e.what());
    return HWCODEC_ERR_COMMON;
  }
}
#endif

extern "C" int ffmpeg_ram_decode(FFmpegRamDecoder *decoder, const uint8_t *data,
                                 int length, const void *obj) {
  try {
    int ret = decoder->decode(data, length, obj);
    if (DataFormat::H265 == decoder->data_format_ && util_decode::has_flag_could_not_find_ref_with_poc()) {
      return HWCODEC_ERR_HEVC_COULD_NOT_FIND_POC;
    } else {
      return ret == 0 ? HWCODEC_SUCCESS : HWCODEC_ERR_COMMON;
    }
  } catch (const std::exception &e) {
    LOG_ERROR(std::string("ffmpeg_ram_decode exception:") + e.what());
  }
  return HWCODEC_ERR_COMMON;
}

#ifdef _WIN32
extern "C" int ffmpeg_ram_decode_no_output(FFmpegRamDecoder *decoder,
                                          const uint8_t *data, int length) {
  try {
    int ret = decoder->decode(data, length, nullptr, false);
    if (DataFormat::H265 == decoder->data_format_ && util_decode::has_flag_could_not_find_ref_with_poc()) {
      return HWCODEC_ERR_HEVC_COULD_NOT_FIND_POC;
    }
    return ret == 0 ? HWCODEC_SUCCESS : HWCODEC_ERR_COMMON;
  } catch (const std::exception &e) {
    LOG_ERROR(std::string("ffmpeg_ram_decode_no_output exception:") + e.what());
  }
  return HWCODEC_ERR_COMMON;
}
#endif

#ifdef _WIN32
extern "C" int ffmpeg_ram_decode_with_callback(FFmpegRamDecoder *decoder,
    const uint8_t *data, int length, const void *obj, RamDecodeCallback callback) {
  if (!callback)
    return HWCODEC_ERR_COMMON;
  try {
    int ret = decoder->decode(data, length, obj, true, callback);
    if (DataFormat::H265 == decoder->data_format_ && util_decode::has_flag_could_not_find_ref_with_poc())
      return HWCODEC_ERR_HEVC_COULD_NOT_FIND_POC;
    return ret == 0 ? HWCODEC_SUCCESS : HWCODEC_ERR_COMMON;
  } catch (const std::exception &e) {
    LOG_ERROR(std::string("ffmpeg_ram_decode_with_callback exception:") + e.what());
  }
  return HWCODEC_ERR_COMMON;
}
#endif
