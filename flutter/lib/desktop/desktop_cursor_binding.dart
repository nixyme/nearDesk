import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';

/// Used by every desktop engine, including detached conversation windows.
class DesktopCursorBinding extends WidgetsFlutterBinding {
  @override
  BinaryMessenger createBinaryMessenger() =>
      DesktopCursorMessenger(super.createBinaryMessenger());
}

/// Keep desktop controls on the arrow cursor. A theme cannot cover all Material
/// controls (notably Material 2 icon buttons and dropdowns).
class DesktopCursorMessenger extends BinaryMessenger {
  const DesktopCursorMessenger(this._delegate);

  final BinaryMessenger _delegate;

  @override
  Future<ByteData?>? send(String channel, ByteData? message) {
    if (channel == SystemChannels.mouseCursor.name && message != null) {
      message = _arrowForClick(message);
    }
    return _delegate.send(channel, message);
  }

  ByteData _arrowForClick(ByteData message) {
    final codec = SystemChannels.mouseCursor.codec;
    final MethodCall call;
    try {
      call = codec.decodeMethodCall(message);
    } on FormatException {
      // Leave malformed messages to the original platform handler.
      return message;
    } on RangeError {
      return message;
    }
    final arguments = call.arguments;
    if (call.method != 'activateSystemCursor' ||
        arguments is! Map ||
        arguments['kind'] != 'click') {
      return message;
    }
    // Text, resize, hidden and remote custom cursors retain their own behavior.
    return codec.encodeMethodCall(MethodCall(call.method, {
      ...arguments,
      'kind': 'basic',
    }));
  }

  @override
  void setMessageHandler(String channel, MessageHandler? handler) =>
      _delegate.setMessageHandler(channel, handler);

  @override
  Future<void> handlePlatformMessage(String channel, ByteData? data,
          PlatformMessageResponseCallback? callback) =>
      // ignore: deprecated_member_use
      _delegate.handlePlatformMessage(channel, data, callback);
}
