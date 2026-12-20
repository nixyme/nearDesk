use super::*;
use crate::{
    codec::{EncoderApi, EncoderCfg},
    hwcodec::HwRamDecoder,
    vram::{VRamDecoder, VRamEncoder, VRamEncoderConfig},
    EncodeInput, ImageFormat, ImageRgb, ImageTexture,
};
use ::hwcodec::{
    common::{DataFormat, Driver},
    ffmpeg::AVHWDeviceType,
    ffmpeg_ram::decode::{DecodeContext as RamContext, Decoder as RamDecoder},
    vram::{decode, FeatureContext},
};
use base::message_proto::{video_frame, EncodedVideoFrame};
use hbb_common::sha2::{Digest, Sha256};

// Adjacent columns alternate Cb and adjacent rows alternate Cr, in limited-range BT.601.
const FULL_CHROMA: &[u8] = include_bytes!("../../../hwcodec/src/res/full-chroma-256x192.h265");
// Same picture with a 253x187 conformance window inside the 256x192 coded surface.
const CROPPED: &[u8] = include_bytes!("../common/hwcodec/fixtures/cropped-full-chroma.h265");
const SUBSAMPLED: &[u8] = include_bytes!("../../../hwcodec/src/res/720p.h265");

fn software_decoder() -> RamDecoder {
    RamDecoder::new(RamContext {
        name: "hevc".into(),
        device_type: AVHWDeviceType::AV_HWDEVICE_TYPE_NONE,
        thread_count: 1,
    })
    .unwrap()
}

// Readback is confined to the comparison. The production decoder returns the shared texture.
pub(super) unsafe fn read_shared_bgra(texture: *mut ID3D11Texture2D) -> (u32, u32, Vec<u8>) {
    let mut desc: D3D11_TEXTURE2D_DESC = mem::zeroed();
    (*texture).GetDesc(&mut desc);
    assert_ne!(desc.MiscFlags & D3D11_RESOURCE_MISC_SHARED, 0);
    let mut producer = ptr::null_mut();
    (*texture).GetDevice(&mut producer);
    let producer = ComPtr(producer);
    let mut dxgi: *mut IDXGIDevice = ptr::null_mut();
    assert!((*producer.0).QueryInterface(&IID_IDXGIDevice, &mut dxgi as *mut _ as _) >= 0);
    let dxgi = ComPtr(dxgi);
    let mut adapter = ptr::null_mut();
    assert!((*dxgi.0).GetAdapter(&mut adapter) >= 0);
    let adapter = ComPtr(adapter);
    let mut device = ptr::null_mut();
    let mut context = ptr::null_mut();
    assert!(
        D3D11CreateDevice(
            adapter.0,
            D3D_DRIVER_TYPE_UNKNOWN,
            ptr::null_mut(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            ptr::null(),
            0,
            D3D11_SDK_VERSION,
            &mut device,
            ptr::null_mut(),
            &mut context
        ) >= 0
    );
    let device = ComPtr(device);
    let context = ComPtr(context);
    let mut resource: *mut IDXGIResource = ptr::null_mut();
    assert!((*texture).QueryInterface(&IID_IDXGIResource, &mut resource as *mut _ as _) >= 0);
    let resource = ComPtr(resource);
    let mut handle = ptr::null_mut();
    assert!((*resource.0).GetSharedHandle(&mut handle) >= 0);
    let mut shared: *mut ID3D11Texture2D = ptr::null_mut();
    assert!(
        (*device.0).OpenSharedResource(handle, &IID_ID3D11Texture2D, &mut shared as *mut _ as _)
            >= 0
    );
    let shared = ComPtr(shared);
    desc.Usage = D3D11_USAGE_STAGING;
    desc.MiscFlags = 0;
    desc.BindFlags = 0;
    desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
    let mut staging = ptr::null_mut();
    assert!((*device.0).CreateTexture2D(&desc, ptr::null(), &mut staging) >= 0);
    let staging = ComPtr(staging);
    (*context.0).CopyResource(staging.0 as _, shared.0 as _);
    let mut mapped = mem::zeroed();
    assert!((*context.0).Map(staging.0 as _, 0, D3D11_MAP_READ, 0, &mut mapped) >= 0);
    let row_bytes = desc.Width as usize * 4;
    let mut pixels = Vec::with_capacity(row_bytes * desc.Height as usize);
    for y in 0..desc.Height as usize {
        pixels.extend_from_slice(slice::from_raw_parts(
            (mapped.pData as *const u8).add(y * mapped.RowPitch as usize),
            row_bytes,
        ));
    }
    (*context.0).Unmap(staging.0 as _, 0);
    (desc.Width, desc.Height, pixels)
}

unsafe fn verify_hevc_texture(texture: *mut ID3D11Texture2D, packet: &[u8]) {
    use ::hwcodec::ffmpeg::AVPixelFormat::{AV_PIX_FMT_YUV420P, AV_PIX_FMT_YUV444P};

    let (width, height, pixels) = read_shared_bgra(texture);
    let mut reference = software_decoder();
    let frame = &reference.decode(packet).unwrap()[0];
    assert_eq!((width as i32, height as i32), (frame.width, frame.height));
    assert!(matches!(
        frame.pixfmt,
        AV_PIX_FMT_YUV444P | AV_PIX_FMT_YUV420P
    ));
    let sample =
        |i: usize, x: usize, y: usize| f32::from(frame.data[i][y * frame.linesize[i] as usize + x]);
    // D3D samples 4:2:0 chroma at the luma pixel center, with linear filtering and clamped edges.
    let chroma_axis = |pixel: usize, extent: u32| {
        let samples = (extent + 1) / 2;
        let position = ((pixel as f32 + 0.5) * samples as f32 / extent as f32 - 0.5)
            .clamp(0., (samples - 1) as f32);
        let lo = position as usize;
        (lo, (lo + 1).min(samples as usize - 1), position.fract())
    };
    let mut max_error = 0;
    for (y, row) in pixels.chunks_exact(width as usize * 4).enumerate() {
        for (x, actual) in row.chunks_exact(4).enumerate() {
            let chroma = |i| {
                if frame.pixfmt == AV_PIX_FMT_YUV444P {
                    return sample(i, x, y);
                }
                let (x0, x1, wx) = chroma_axis(x, width);
                let (y0, y1, wy) = chroma_axis(y, height);
                let top = sample(i, x0, y0) * (1. - wx) + sample(i, x1, y0) * wx;
                let bottom = sample(i, x0, y1) * (1. - wx) + sample(i, x1, y1) * wx;
                top * (1. - wy) + bottom * wy
            };
            let luma = (sample(0, x, y) - 16.) * 255. / 219.;
            let (u, v) = (chroma(1) - 128., chroma(2) - 128.);
            let bgra = [
                luma + 2.01723 * u,
                luma - 0.39176 * u - 0.81297 * v,
                luma + 1.59603 * v,
                255.,
            ];
            for (&got, expected) in actual.iter().zip(bgra) {
                max_error = max_error.max(got.abs_diff(expected.round().clamp(0., 255.) as u8));
            }
        }
    }
    println!(
        "HEVC {:?} {width}x{height} shared texture, maximum BGRA channel error {max_error}/255",
        frame.pixfmt
    );
    assert!(max_error <= 3);
}

unsafe fn desktop_texture(
    device: *mut ID3D11Device,
    width: u32,
    height: u32,
) -> ComPtr<ID3D11Texture2D> {
    let mut pixels = vec![0xfff4f4f4u32; width as usize * height as usize];
    for (y, row) in pixels.chunks_exact_mut(width as usize).enumerate() {
        if y % 24 < 14 {
            for glyph in row.chunks_exact_mut(9) {
                glyph[1] = 0xff2040c0;
                glyph[3] = 0xffb03020;
                glyph[5] = 0xff202020;
            }
        }
    }
    let mut desc: D3D11_TEXTURE2D_DESC = mem::zeroed();
    desc.Width = width;
    desc.Height = height;
    desc.MipLevels = 1;
    desc.ArraySize = 1;
    desc.Format = winapi::shared::dxgiformat::DXGI_FORMAT_B8G8R8A8_UNORM;
    desc.SampleDesc.Count = 1;
    desc.Usage = D3D11_USAGE_DEFAULT;
    desc.BindFlags = D3D11_BIND_SHADER_RESOURCE;
    let initial = D3D11_SUBRESOURCE_DATA {
        pSysMem: pixels.as_ptr() as _,
        SysMemPitch: width * 4,
        SysMemSlicePitch: width * height * 4,
    };
    let mut texture = ptr::null_mut();
    assert!((*device).CreateTexture2D(&desc, &initial, &mut texture) >= 0);
    ComPtr(texture)
}

fn desktop_encoder(
    device: *mut ID3D11Device,
    luid: i64,
    width: u32,
    height: u32,
    format: DataFormat,
    i444: bool,
) -> VRamEncoder {
    VRamEncoder::new(
        EncoderCfg::VRAM(VRamEncoderConfig {
            device: AdapterDevice {
                device: device as _,
                vendor_id: 0x10de,
                luid,
            },
            width: width as _,
            height: height as _,
            quality: 1.0,
            feature: FeatureContext {
                driver: Driver::NV,
                vendor: Driver::NV,
                luid,
                data_format: format,
            },
            keyframe_interval: None,
        }),
        i444,
    )
    .unwrap()
}

unsafe fn changing_desktop_packets(
    device: *mut ID3D11Device,
    luid: i64,
    format: DataFormat,
    i444: bool,
) -> Vec<EncodedVideoFrame> {
    let (width, height) = (3840, 2160);
    let desktop = desktop_texture(device, width, height);
    let mut context = ptr::null_mut();
    (*device).GetImmediateContext(&mut context);
    let context = ComPtr(context);
    let mut encoder = desktop_encoder(device, luid, width, height, format, i444);
    let mut sequence = Vec::new();
    for i in 0..33u32 {
        // Each new tile remains visible and depends on the preceding pictures.
        let left = (i % 8) * 384;
        let top = (i / 8) * 192;
        let area = D3D11_BOX {
            left,
            top,
            front: 0,
            right: left + 128,
            bottom: top + 64,
            back: 1,
        };
        let color = 0xff0030e0 | ((i * 7) << 16);
        let tile = [color; 128 * 64];
        (*context.0).UpdateSubresource(desktop.0 as _, 0, &area, tile.as_ptr() as _, 128 * 4, 0);
        let vf = encoder
            .encode_to_message(EncodeInput::Texture((desktop.0 as _, 0)), i64::from(i) * 16)
            .unwrap();
        let mut packets = match vf.union.unwrap() {
            video_frame::Union::H264s(f) | video_frame::Union::H265s(f) => f.frames,
            _ => panic!("expected H.264 or HEVC"),
        };
        assert_eq!(packets.len(), 1);
        let packet = packets.pop().unwrap();
        assert_eq!(packet.key, i == 0);
        sequence.push(packet);
    }
    sequence
}

// A host does not need a local NVDEC/CUDA context to send images to a
// different GPU. Exercise the actual capture device with synthetic pixels.
#[test]
#[ignore = "requires an NVIDIA display with DXGI duplication and HEVC 4:4:4 NVENC"]
fn host_encodes_4k_on_capture_device_without_local_nvdec() {
    use ::hwcodec::ffmpeg::AVPixelFormat::AV_PIX_FMT_YUV444P;
    let display = Displays::new().unwrap().find(|display| unsafe {
        let mut desc = mem::zeroed();
        !display.adapter.is_null() && (*display.adapter.0).GetDesc1(&mut desc) == S_OK
            && desc.VendorId == 0x10de
    }).expect("NVIDIA display");
    let mut capture = Capturer::new(display).unwrap();
    assert!(!capture.is_gdi());
    let before = capture.device();
    assert!(!before.device.is_null());
    assert!(capture.set_gdi());
    capture.cancel_gdi();
    assert!(!capture.is_gdi());
    capture.set_output_texture(true);
    let device = capture.device();
    assert_eq!(device.device, before.device);
    let packets = unsafe {
        changing_desktop_packets(device.device.cast(), device.luid, DataFormat::H265, true)
    };
    let mut decoder = software_decoder();
    for (index, packet) in packets.iter().enumerate() {
        assert_eq!(packet.pts, index as i64 * 16);
        let frames = decoder.decode(&packet.data).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!((frames[0].width, frames[0].height), (3840, 2160));
        assert_eq!(frames[0].pixfmt, AV_PIX_FMT_YUV444P);
    }
    assert_eq!(packets.len(), 33);
}

#[test]
#[ignore = "requires NVIDIA NVENC, NVDEC and D3D11VA at 4K"]
fn gpu_backlog_preserves_prediction_pixels() {
    let contexts = decode::available();
    let hevc = contexts.iter().find(|c| c.hevc_i444).unwrap();
    let h264 = contexts
        .iter()
        .find(|c| {
            c.luid == hevc.luid && c.data_format == DataFormat::H264 && c.driver == Driver::FFMPEG
        })
        .unwrap();
    let mut probe = decode::Decoder::new(hevc.clone()).unwrap();
    let first = probe.decode(FULL_CHROMA).unwrap()[0].texture as *mut ID3D11Texture2D;
    let mut device = ptr::null_mut();
    unsafe { (*first).GetDevice(&mut device) };
    let device = ComPtr(device);
    drop(probe);

    for ctx in [hevc, h264] {
        let sequence =
            unsafe { changing_desktop_packets(device.0, ctx.luid, ctx.data_format, ctx.hevc_i444) };
        let mut stream_hash = Sha256::new();
        for packet in &sequence {
            stream_hash.update(&packet.data);
        }
        let mut pixel_hash = Sha256::new();
        let mut probe = decode::Decoder::new(ctx.clone()).unwrap();
        for packet in &sequence[..3] {
            assert!(probe.decode_packet(&packet.data, false).unwrap().is_empty());
        }
        assert_eq!(probe.decode(&sequence[3].data).unwrap().len(), 1);
        drop(probe);

        let mut sequential = VRamDecoder::open(ctx.clone()).unwrap();
        let mut grouped = VRamDecoder::open(ctx.clone()).unwrap();
        if ctx.hevc_i444 {
            // The first undisplayed key changes both the previous resolution and chroma.
            for decoder in [&mut sequential, &mut grouped] {
                assert!(!decoder.decode(SUBSAMPLED).unwrap().is_empty());
                assert!(!decoder.output_i444());
            }
        }
        let mut reference = ImageTexture::default();
        let mut actual = ImageTexture::default();
        let mut previous: Option<Vec<u8>> = None;
        for (i, group) in sequence.chunks(4).enumerate() {
            for packet in group {
                assert!(sequential
                    .decode_to_texture(slice::from_ref(packet), &mut reference)
                    .unwrap());
            }
            assert!(grouped.decode_to_texture(group, &mut actual).unwrap());
            assert_eq!(grouped.output_i444(), ctx.hevc_i444);
            let (w, h, pixels) = unsafe { read_shared_bgra(actual.texture as _) };
            pixel_hash.update(&pixels);
            let (_, _, expected) = unsafe { read_shared_bgra(reference.texture as _) };
            assert_eq!((w, h), (3840, 2160));
            assert!(
                pixels == expected,
                "pixels differ at group {i} for {:?}",
                ctx.data_format
            );
            let last = (i * 4 + group.len() - 1) as u32;
            let offset = (((last / 8) * 192 + 32) * w + (last % 8) * 384 + 64) as usize * 4;
            if let Some(older) = &previous {
                assert_ne!(
                    pixels[offset..offset + 3],
                    older[offset..offset + 3],
                    "stale texture at group {i}"
                );
            }
            previous = Some(pixels);
        }

        // Check the Windows pixel-buffer fallback on the same inter-predicted frames.
        let (mut serial_ram, mut grouped_ram) = (
            HwRamDecoder::d3d11va_for_test(ctx.data_format),
            HwRamDecoder::d3d11va_for_test(ctx.data_format),
        );
        let mut serial_rgb = ImageRgb::new(ImageFormat::ABGR, 64);
        let mut grouped_rgb = ImageRgb::new(ImageFormat::ABGR, 64);
        let (mut scratch, mut chroma) = (Vec::new(), None);
        for group in [&sequence[..4], &sequence[4..5]] {
            for packet in group {
                assert!(serial_ram
                    .decode_to_rgb(&packet.data, &mut serial_rgb, &mut scratch, &mut chroma)
                    .unwrap());
            }
            assert!(grouped_ram
                .decode_batch_to_rgb(group, &mut grouped_rgb, &mut scratch, &mut chroma)
                .unwrap());
            assert!(
                grouped_rgb.raw == serial_rgb.raw,
                "RAM output differs for {:?}",
                ctx.data_format
            );
        }
        drop((serial_ram, grouped_ram));

        let (mut serial_times, mut group_times, mut frame_times) =
            (Vec::new(), Vec::new(), Vec::new());
        // Alternate complete passes. Exclude the first four frames and time only decode to texture.
        for batch in [false, true, true, false] {
            for (i, group) in sequence.chunks_exact(4).enumerate() {
                let start = std::time::Instant::now();
                if batch {
                    assert!(grouped.decode_to_texture(group, &mut actual).unwrap());
                } else {
                    for packet in group {
                        let frame_start = std::time::Instant::now();
                        assert!(sequential
                            .decode_to_texture(slice::from_ref(packet), &mut reference)
                            .unwrap());
                        if i > 0 {
                            frame_times.push(frame_start.elapsed());
                        }
                    }
                }
                let elapsed = start.elapsed();
                if i > 0 {
                    (if batch {
                        &mut group_times
                    } else {
                        &mut serial_times
                    })
                    .push(elapsed);
                }
            }
        }
        serial_times.sort();
        group_times.sort();
        frame_times.sort();
        println!("4K {:?} moving desktop, single-frame median {:?}, stream SHA-256 {:x}, visible pixels SHA-256 {:x}",
            ctx.data_format, (frame_times[27] + frame_times[28]) / 2, stream_hash.finalize(), pixel_hash.finalize());
        println!("4K {:?} {:?} four-frame backlog, median of 14: output every frame {:?}, output latest {:?}; all 9 displayed pictures pixel-identical",
            ctx.data_format, ctx.driver, (serial_times[6] + serial_times[7]) / 2,
            (group_times[6] + group_times[7]) / 2);
    }
}

#[test]
#[ignore = "requires NVIDIA HEVC Main10 and full-chroma decode"]
fn mapped_surface_is_released_after_render_rejection() {
    let packet = include_bytes!("../common/hwcodec/fixtures/main10-256x192.h265");
    let adapter = decode::available()
        .into_iter()
        .find(|c| c.hevc_i444)
        .unwrap();
    let mut decoder = decode::Decoder::new(adapter).unwrap();
    // The output shader accepts 8-bit pictures. Reject more Main10 pictures
    // than the two available NVDEC output surfaces, then reuse the decoder.
    for _ in 0..4 {
        assert!(decoder.decode(packet).is_err());
    }
    let texture = decoder.decode(CROPPED).unwrap()[0].texture;
    unsafe { verify_hevc_texture(texture as _, CROPPED) };
}

#[test]
#[ignore = "requires an NVIDIA adapter with HEVC 4:4:4 encode and decode"]
fn full_chroma_texture_and_in_place_refresh() {
    let _ = hbb_common::env_logger::Builder::from_env(
        hbb_common::env_logger::Env::default().default_filter_or("hwcodec=trace"),
    )
    .is_test(true)
    .try_init();
    let adapter = decode::available()
        .into_iter()
        .find(|c| c.hevc_i444)
        .expect("HEVC 4:4:4 texture probe did not pass on this machine");
    let luid = adapter.luid;
    let mut decoder = decode::Decoder::new(adapter.clone()).unwrap();
    for packet in [FULL_CHROMA, CROPPED] {
        let texture = decoder.decode(packet).unwrap()[0].texture;
        assert!(decoder.output_i444());
        unsafe { verify_hevc_texture(texture as _, packet) };
        let texture = decoder.decode(SUBSAMPLED).unwrap()[0].texture;
        assert!(!decoder.output_i444());
        unsafe { verify_hevc_texture(texture as _, SUBSAMPLED) };
    }
    let frame = &decoder.decode(SUBSAMPLED).unwrap()[0];
    let texture = frame.texture as *mut ID3D11Texture2D;
    let mut device = ptr::null_mut();
    unsafe { (*texture).GetDevice(&mut device) };
    let device = ComPtr(device);
    let (width, height) = (3840, 2160);
    let desktop = unsafe { desktop_texture(device.0, width, height) };
    let make_encoder = || desktop_encoder(device.0, luid, width, height, DataFormat::H265, true);
    let mut encoder = make_encoder();
    for index in 0..7 {
        let refresh = index == 3 || index == 5;
        if refresh {
            assert!(encoder.request_keyframe());
        }
        let vf = encoder
            .encode_to_message(EncodeInput::Texture((desktop.0 as _, 0)), index * 16)
            .unwrap();
        let Some(video_frame::Union::H265s(frames)) = vf.union else {
            panic!("expected HEVC")
        };
        assert_eq!(frames.frames[0].key, index == 0 || refresh);
        if refresh {
            let gpu = &decoder.decode(&frames.frames[0].data).unwrap()[0];
            assert_eq!((gpu.width, gpu.height), (width as i32, height as i32));
            assert!(decoder.output_i444());
            // Reconnect on a separate GPU decoder while the first session is still active.
            let mut fresh_gpu = decode::Decoder::new(adapter.clone()).unwrap();
            let gpu_frame = &fresh_gpu.decode(&frames.frames[0].data).unwrap()[0];
            assert_eq!(
                (gpu_frame.width, gpu_frame.height),
                (width as i32, height as i32)
            );
            assert!(fresh_gpu.output_i444());
            // A fresh software decoder also needs all the parameter sets in this packet.
            let mut fresh = software_decoder();
            let recovered = &fresh.decode(&frames.frames[0].data).unwrap()[0];
            assert_eq!(
                (recovered.width, recovered.height),
                (width as i32, height as i32)
            );
            assert_eq!(
                recovered.pixfmt,
                ::hwcodec::ffmpeg::AVPixelFormat::AV_PIX_FMT_YUV444P
            );
        }
    }

    let mut retained = Vec::new();
    let mut recreated = Vec::new();
    for sample in 0..10 {
        // Alternate order and discard the warmup pair. Both timings end once
        // the host has the encoded bytes, with exactly the same texture and settings.
        for rebuild in [sample % 2 == 0, sample % 2 != 0] {
            let start = std::time::Instant::now();
            let mut temporary;
            let active = if rebuild {
                temporary = make_encoder();
                &mut temporary
            } else {
                assert!(encoder.request_keyframe());
                &mut encoder
            };
            let packet = active
                .encode_to_message(EncodeInput::Texture((desktop.0 as _, 0)), 128 + sample * 16)
                .unwrap();
            let elapsed = start.elapsed();
            assert!(
                matches!(packet.union, Some(video_frame::Union::H265s(ref f)) if f.frames[0].key)
            );
            if sample > 0 {
                if rebuild {
                    recreated.push(elapsed);
                } else {
                    retained.push(elapsed);
                }
            }
        }
    }
    retained.sort();
    recreated.sort();
    println!(
        "4K HEVC 4:4:4 refresh, median of 9: retained {:?}, recreated {:?}",
        retained[4], recreated[4]
    );

    // Give both playback paths the same sequence. Time until a shared texture
    // or a display-ready CPU pixel buffer is available, excluding presentation.
    let mut sequence = Vec::new();
    assert!(encoder.request_keyframe());
    for index in 0..16 {
        let vf = encoder
            .encode_to_message(EncodeInput::Texture((desktop.0 as _, 0)), 400 + index * 16)
            .unwrap();
        let Some(video_frame::Union::H265s(frames)) = vf.union else {
            panic!("expected HEVC")
        };
        sequence.push(frames.frames[0].data.clone());
    }
    drop(encoder);
    let mut ram = HwRamDecoder::d3d11va_for_test(DataFormat::H265);
    let mut rgb = ImageRgb::new(ImageFormat::ABGR, 64);
    let mut scratch = Vec::new();
    let mut chroma = None;
    let mut texture_times = Vec::new();
    let mut pixel_times = Vec::new();
    // Play each complete GOP in isolation, then reverse the order. A remote
    // viewer ordinarily does not switch between two CUDA contexts every frame.
    for use_texture in [true, false, false, true] {
        for (index, data) in sequence.iter().enumerate() {
            let start = std::time::Instant::now();
            let samples = if use_texture {
                assert!(!decoder.decode(data).unwrap().is_empty());
                assert!(decoder.output_i444());
                &mut texture_times
            } else {
                assert!(ram
                    .decode_to_rgb(data, &mut rgb, &mut scratch, &mut chroma)
                    .unwrap());
                assert_eq!(chroma, Some(base::message_proto::Chroma::I444));
                assert_eq!((rgb.w, rgb.h), (width as usize, height as usize));
                &mut pixel_times
            };
            if index > 2 {
                samples.push(start.elapsed());
            }
        }
    }
    texture_times.sort();
    pixel_times.sort();
    println!(
        "4K HEVC 4:4:4 playback, median of 26: shared texture {:?}, RAM pixels {:?} ({:?})",
        (texture_times[12] + texture_times[13]) / 2,
        (pixel_times[12] + pixel_times[13]) / 2,
        ram.info.hwdevice
    );
}
