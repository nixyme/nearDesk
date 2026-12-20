import 'dart:async';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/common.dart' show bool2option, option2bool;
import 'package:flutter_hbb/consts.dart' show kOptionD3DRender;
import 'package:flutter_hbb/models/texture_lifecycle.dart';

class NativeTexture {
  final created = Completer<int?>();
  final pointer = Completer<int?>();
  final released = <int>[];
  final attached = <int>[];
  final failures = <Object>[];
  final cleanupErrors = <Object>[];
  int allocations = 0;
  int outputCalls = 0;
  int detachments = 0;
  bool releaseFails = false;
  bool attachFails = false;
  bool detachFails = false;

  late final life = TextureLifecycle(
    allocate: () {
      allocations++;
      return created.future;
    },
    output: (_) {
      outputCalls++;
      return pointer.future;
    },
    attach: (id, ptr) {
      attached.add(id);
      if (attachFails) throw StateError('attach failure');
    },
    detach: () {
      detachments++;
      if (detachFails) throw StateError('detach failure');
    },
    release: (id) async {
      released.add(id);
      if (releaseFails) throw StateError('release failure');
    },
    onFailure: failures.add,
    onCleanupError: cleanupErrors.add,
    releaseDelay: Duration.zero,
  );
}

Future<void> turn() => Future<void>.delayed(Duration.zero);

void main() {
  test('D3D rendering defaults to automatic and an explicit off survives reload', () {
    expect(option2bool(kOptionD3DRender, ''), isTrue);
    expect(option2bool(kOptionD3DRender, 'Y'), isTrue);
    final off = bool2option(kOptionD3DRender, false);
    expect(off, 'N');
    expect(option2bool(kOptionD3DRender, off), isFalse);
    expect(bool2option(kOptionD3DRender, true), 'Y');
  });

  test('a healthy output stays attached until disposal', () async {
    final native = NativeTexture();
    native.created.complete(0); // Zero is a valid Flutter texture ID.
    native.pointer.complete(42);
    await native.life.create();
    expect(native.attached, [0]);
    expect(native.failures, isEmpty);
    expect(native.released, isEmpty);
    await native.life.dispose();
    expect(native.detachments, 1);
    expect(native.released, [0]);
  });

  for (final id in <int?>[null, -1]) {
    test('creation result $id triggers fallback once', () async {
      final native = NativeTexture();
      native.created.complete(id);
      await native.life.create();
      await native.life.dispose();
      expect(native.failures, hasLength(1));
      expect(native.outputCalls, 0);
      expect(native.detachments, 0);
      expect(native.released, isEmpty);
    });
  }

  for (final ptr in <int?>[null, 0, -1]) {
    test('output result $ptr releases allocation and triggers fallback',
        () async {
      final native = NativeTexture();
      native.created.complete(11);
      native.pointer.complete(ptr);
      await native.life.create();
      await native.life.dispose();
      expect(native.failures, hasLength(1));
      expect(native.released, [11]);
      expect(native.attached, isEmpty);
      expect(native.detachments, 0);
    });
  }

  test('an allocation exception triggers fallback', () async {
    final native = NativeTexture();
    final creation = native.life.create();
    native.created.completeError(StateError('allocation failed'));
    await creation;
    expect(native.failures, hasLength(1));
    expect(native.released, isEmpty);
  });

  test('an output exception is caught after the second await', () async {
    final native = NativeTexture();
    native.created.complete(12);
    final creation = native.life.create();
    await turn();
    native.pointer.completeError(StateError('output failed'));
    await creation;
    expect(native.failures, hasLength(1));
    expect(native.released, [12]);
  });

  test('close during allocation releases late ID without attaching', () async {
    final native = NativeTexture();
    final creation = native.life.create();
    final disposal = native.life.dispose();
    native.created.complete(13);
    await Future.wait([creation, disposal]);
    expect(native.outputCalls, 0);
    expect(native.attached, isEmpty);
    expect(native.failures, isEmpty);
    expect(native.released, [13]);
    expect(native.detachments, 0);
  });

  test('close during output lookup does not release a live lookup', () async {
    final native = NativeTexture();
    native.created.complete(14);
    final creation = native.life.create();
    await turn();
    final disposal = native.life.dispose();
    await turn();
    expect(native.released, isEmpty);
    native.pointer.complete(42);
    await Future.wait([creation, disposal]);
    expect(native.attached, isEmpty);
    expect(native.released, [14]);
    expect(native.detachments, 0);
  });

  test('late failure from a closed view cannot change the new view policy',
      () async {
    final native = NativeTexture();
    native.created.complete(15);
    final creation = native.life.create();
    await turn();
    final disposal = native.life.dispose();
    native.pointer.completeError(StateError('old output failed'));
    await Future.wait([creation, disposal]);
    expect(native.failures, isEmpty);
    expect(native.released, [15]);
  });

  test('repeated calls allocate and release exactly once', () async {
    final native = NativeTexture();
    native.created.complete(16);
    native.pointer.complete(42);
    await Future.wait([native.life.create(), native.life.create()]);
    await Future.wait([native.life.dispose(), native.life.dispose()]);
    expect(native.allocations, 1);
    expect(native.detachments, 1);
    expect(native.released, [16]);
  });

  test('a disposed owner cannot start allocating again', () async {
    final native = NativeTexture();
    await native.life.dispose();
    await native.life.create();
    expect(native.allocations, 0);
  });

  test('all views invalidate immediately before any cleanup finishes',
      () async {
    final natives = List.generate(16, (_) => NativeTexture());
    final creations = [for (final n in natives) n.life.create()];
    final disposals = [for (final n in natives) n.life.dispose()];
    for (var i = 0; i < natives.length; i++) {
      natives[i].created.complete(i);
    }
    await Future.wait([...creations, ...disposals]);
    for (var i = 0; i < natives.length; i++) {
      expect(natives[i].attached, isEmpty);
      expect(natives[i].released, [i]);
    }
  });

  test('old detach runs before replacement attach and never runs late',
      () async {
    var registered = -1;
    TextureLifecycle owner(int id) => TextureLifecycle(
          allocate: () async => id,
          output: (_) async => 42,
          attach: (id, _) {
            registered = id;
          },
          detach: () {
            registered = -1;
          },
          release: (_) async {},
          onFailure: (e) => fail('$e'),
          onCleanupError: (e) => fail('$e'),
          releaseDelay: const Duration(milliseconds: 5),
        );
    final old = owner(1), replacement = owner(2);
    await old.create();
    final disposing = old.dispose();
    expect(registered, -1);
    await replacement.create();
    await disposing;
    expect(registered, 2);
    await replacement.dispose();
  });

  test('native cleanup failure is reported without an unhandled future',
      () async {
    final native = NativeTexture()..releaseFails = true;
    native.created.complete(17);
    native.pointer.complete(42);
    await native.life.create();
    await native.life.dispose();
    expect(native.cleanupErrors, hasLength(1));
    expect(native.released, [17]);
  });

  test('failed native detach keeps the referenced allocation alive', () async {
    final native = NativeTexture()..detachFails = true;
    native.created.complete(19);
    native.pointer.complete(42);
    await native.life.create();
    await native.life.dispose();
    await native.life.dispose();
    expect(native.detachments, 1);
    expect(native.cleanupErrors, hasLength(1));
    expect(native.released, isEmpty);
  });

  test('partial registration is detached before releasing its allocation',
      () async {
    final native = NativeTexture()..attachFails = true;
    native.created.complete(20);
    native.pointer.complete(42);
    await native.life.create();
    await native.life.dispose();
    expect(native.failures, hasLength(1));
    expect(native.detachments, 1);
    expect(native.released, [20]);
  });

  test(
      'partial registration with failed cleanup is never freed while referenced',
      () async {
    final native = NativeTexture()
      ..attachFails = true
      ..detachFails = true;
    native.created.complete(21);
    native.pointer.complete(42);
    await native.life.create();
    expect(native.failures, hasLength(1));
    expect(native.cleanupErrors, hasLength(1));
    expect(native.released, isEmpty);
  });

  test('retained session disposal preserves its unregister policy', () async {
    final native = NativeTexture();
    native.created.complete(18);
    native.pointer.complete(42);
    await native.life.create();
    await native.life.dispose(unregister: false);
    expect(native.detachments, 0);
    expect(native.released, [18]);
  });
}
