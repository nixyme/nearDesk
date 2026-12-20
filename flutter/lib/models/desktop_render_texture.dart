import 'package:flutter/material.dart';
import 'package:flutter_gpu_texture_renderer/flutter_gpu_texture_renderer.dart';
import 'package:flutter_hbb/common/shared_state.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:get/get.dart';

import '../../common.dart';
import './platform_model.dart';
import './texture_lifecycle.dart';

import 'package:texture_rgba_renderer/texture_rgba_renderer.dart'
    if (dart.library.html) 'package:flutter_hbb/web/texture_rgba_renderer.dart';

class _PixelbufferTexture {
  TextureLifecycle? _lifecycle;
  final textureRenderer = TextureRgbaRenderer();

  create(int display, SessionID sessionId, FFI ffi) {
    final key = bind.getNextTextureKey();
    _lifecycle = TextureLifecycle(
      allocate: () => textureRenderer.createTexture(key),
      output: (_) => textureRenderer.getTexturePtr(key),
      attach: (id, ptr) {
        ffi.textureModel.setRgbaTextureId(display: display, id: id);
        platformFFI.registerPixelbufferTexture(sessionId, display, ptr);
      },
      detach: () =>
          platformFFI.registerPixelbufferTexture(sessionId, display, 0),
      release: (_) async {
        await textureRenderer.closeTexture(key);
      },
      onFailure: (error) {
        debugPrint('Pixel texture creation failed: $error');
        platformFFI.pixelTextureFailed(sessionId, display);
      },
      onCleanupError: (error) =>
          debugPrint('Pixel texture cleanup failed: $error'),
    )..create();
  }

  Future<void> destroy(bool unregisterTexture) async {
    await _lifecycle?.dispose(unregister: unregisterTexture);
  }
}

class _GpuTexture {
  TextureLifecycle? _lifecycle;
  final support = bind.mainHasGpuTextureRender();
  final gpuTextureRenderer = FlutterGpuTextureRenderer();

  create(int display, SessionID sessionId, FFI ffi) {
    if (!support) return;
    _lifecycle = TextureLifecycle(
      allocate: gpuTextureRenderer.registerTexture,
      output: gpuTextureRenderer.output,
      attach: (id, ptr) {
        ffi.textureModel.setGpuTextureId(display: display, id: id);
        platformFFI.registerGpuTexture(sessionId, display, ptr);
      },
      detach: () => platformFFI.registerGpuTexture(sessionId, display, 0),
      release: (id) async {
        await gpuTextureRenderer.unregisterTexture(id);
      },
      onFailure: (error) {
        debugPrint('GPU texture creation failed, using pixel output: $error');
        bind.sessionGpuTextureFailed(sessionId: sessionId, display: display);
      },
      onCleanupError: (error) =>
          debugPrint('GPU texture cleanup failed: $error'),
    )..create();
  }

  Future<void> destroy(bool unregisterTexture) async {
    await _lifecycle?.dispose(unregister: unregisterTexture);
  }
}

class _Control {
  RxInt textureID = (-1).obs;

  int _rgbaTextureId = -1;
  int get rgbaTextureId => _rgbaTextureId;
  int _gpuTextureId = -1;
  int get gpuTextureId => _gpuTextureId;
  bool _isGpuTexture = false;
  bool get isGpuTexture => _isGpuTexture;

  setTextureType({bool gpuTexture = false}) {
    _isGpuTexture = gpuTexture;
    textureID.value = _isGpuTexture ? gpuTextureId : rgbaTextureId;
  }

  setRgbaTextureId(int id) {
    _rgbaTextureId = id;
    textureID.value = _isGpuTexture ? gpuTextureId : rgbaTextureId;
  }

  setGpuTextureId(int id) {
    _gpuTextureId = id;
    textureID.value = _isGpuTexture ? gpuTextureId : rgbaTextureId;
  }
}

class TextureModel {
  final WeakReference<FFI> parent;
  final Map<int, _Control> _control = {};
  final Map<int, _PixelbufferTexture> _pixelbufferRenderTextures = {};
  final Map<int, _GpuTexture> _gpuRenderTextures = {};

  TextureModel(this.parent);

  setTextureType({required int display, required bool gpuTexture}) {
    debugPrint("setTextureType: display=$display, isGpuTexture=$gpuTexture");
    ensureControl(display);
    _control[display]?.setTextureType(gpuTexture: gpuTexture);
    // For versions that do not support multiple displays, the display parameter is always 0, need set type of current display
    final ffi = parent.target;
    if (ffi == null) return;
    if (!ffi.ffiModel.pi.isSupportMultiDisplay) {
      final currentDisplay = CurrentDisplayState.find(ffi.id).value;
      if (currentDisplay != display) {
        debugPrint(
            "setTextureType: currentDisplay=$currentDisplay, isGpuTexture=$gpuTexture");
        ensureControl(currentDisplay);
        _control[currentDisplay]?.setTextureType(gpuTexture: gpuTexture);
      }
    }
  }

  setRgbaTextureId({required int display, required int id}) {
    ensureControl(display);
    _control[display]?.setRgbaTextureId(id);
  }

  setGpuTextureId({required int display, required int id}) {
    ensureControl(display);
    _control[display]?.setGpuTextureId(id);
  }

  RxInt getTextureId(int display) {
    ensureControl(display);
    return _control[display]!.textureID;
  }

  updateCurrentDisplay(int curDisplay) {
    if (isWeb) return;
    final ffi = parent.target;
    if (ffi == null) return;
    tryCreateTexture(int idx) {
      if (!_pixelbufferRenderTextures.containsKey(idx)) {
        final renderTexture = _PixelbufferTexture();
        _pixelbufferRenderTextures[idx] = renderTexture;
        renderTexture.create(idx, ffi.sessionId, ffi);
      }
      if (!_gpuRenderTextures.containsKey(idx)) {
        final renderTexture = _GpuTexture();
        _gpuRenderTextures[idx] = renderTexture;
        renderTexture.create(idx, ffi.sessionId, ffi);
      }
    }

    tryRemoveTexture(int idx) {
      _control.remove(idx);
      if (_pixelbufferRenderTextures.containsKey(idx)) {
        _pixelbufferRenderTextures[idx]!.destroy(true);
        _pixelbufferRenderTextures.remove(idx);
      }
      if (_gpuRenderTextures.containsKey(idx)) {
        _gpuRenderTextures[idx]!.destroy(true);
        _gpuRenderTextures.remove(idx);
      }
    }

    if (curDisplay == kAllDisplayValue) {
      final displays = ffi.ffiModel.pi.getCurDisplays();
      for (var i = 0; i < displays.length; i++) {
        tryCreateTexture(i);
      }
    } else {
      tryCreateTexture(curDisplay);
      for (var i = 0; i < ffi.ffiModel.pi.displays.length; i++) {
        if (i != curDisplay) {
          tryRemoveTexture(i);
        }
      }
    }
  }

  Future<void> onRemotePageDispose(bool closeSession) {
    // Start every disposal before awaiting native cleanup. All pending creators
    // must be invalidated while this page is being removed.
    final pending = <Future<void>>[
      for (final texture in _pixelbufferRenderTextures.values)
        texture.destroy(closeSession),
      for (final texture in _gpuRenderTextures.values)
        texture.destroy(closeSession),
    ];
    _pixelbufferRenderTextures.clear();
    _gpuRenderTextures.clear();
    _control.clear();
    return Future.wait(pending);
  }

  Future<void> onViewCameraPageDispose(bool closeSession) =>
      onRemotePageDispose(closeSession);

  ensureControl(int display) {
    var ctl = _control[display];
    if (ctl == null) {
      ctl = _Control();
      _control[display] = ctl;
    }
  }
}
