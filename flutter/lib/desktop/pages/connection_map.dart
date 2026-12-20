import 'dart:math' as math;
import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'connection_art.dart';

enum ConnectionLine {
  none,
  waiting,
  live,
  files,
  sync,
  filesAndSync;

  bool get fileOnly => this == files || this == sync || this == filesAndSync;

  static ConnectionLine fileLink(
          {required bool transfer, required bool sync}) =>
      !sync
          ? files
          : transfer
              ? filesAndSync
              : ConnectionLine.sync;
}

typedef ConnectionNode = ({ConnectionLine line, Widget child});

/// Layout and paint share the measured card positions. No frame callbacks or
/// global keys are needed when a permission panel opens or a transfer finishes.
class ConnectionMap extends MultiChildRenderObjectWidget {
  final List<ConnectionLine> incoming, outgoing;
  final Color live, muted, background;

  ConnectionMap(
      {required Widget local,
      required List<ConnectionNode> left,
      required List<ConnectionNode> right,
      required this.live,
      required this.muted,
      required this.background,
      super.key})
      : incoming = [for (final node in left) node.line],
        outgoing = [for (final node in right) node.line],
        super(children: [
          local,
          for (final node in [...left, ...right]) node.child
        ]);

  @override
  RenderObject createRenderObject(BuildContext context) => _MapLayout(this);

  @override
  void updateRenderObject(BuildContext context, RenderObject renderObject) {
    (renderObject as _MapLayout).update(this);
  }
}

class _MapData extends ContainerBoxParentData<RenderBox> {}

class _MapLayout extends RenderBox
    with
        ContainerRenderObjectMixin<RenderBox, _MapData>,
        RenderBoxContainerDefaultsMixin<RenderBox, _MapData> {
  List<ConnectionLine> left, right;
  Color live, muted, background;
  _MapLayout(ConnectionMap config)
      : left = config.incoming,
        right = config.outgoing,
        live = config.live,
        muted = config.muted,
        background = config.background;

  void update(ConnectionMap config) {
    if (left.length != config.incoming.length ||
        right.length != config.outgoing.length ||
        _hasFileLink !=
            (config.incoming.any((l) => l.fileOnly) ||
                config.outgoing.any((l) => l.fileOnly))) {
      markNeedsLayout();
    } else {
      markNeedsPaint();
    }
    left = config.incoming;
    right = config.outgoing;
    live = config.live;
    muted = config.muted;
    background = config.background;
  }

  @override
  void setupParentData(RenderBox child) {
    if (child.parentData is! _MapData) child.parentData = _MapData();
  }

  static const _gap = 14.0;
  bool get _stacked => constraints.maxWidth < 660;
  bool get _hasFileLink =>
      left.any((l) => l.fileOnly) || right.any((l) => l.fileOnly);
  _MapData _data(RenderBox child) => child.parentData! as _MapData;

  @override
  void performLayout() {
    final width = constraints.maxWidth;
    final mid = (width * .19).clamp(148.0, 208.0);
    final lane = (width *
            (width < 715
                ? .05
                : width < 855
                    ? .066
                    : .082))
        .clamp(32.0, 102.0);
    final gutter = _stacked && _hasFileLink ? 48.0 : 28.0;
    final side = _stacked ? width - gutter : (width - mid - lane * 2) / 2.08;
    final other = _stacked ? side : side * 1.08;
    final hub = firstChild!;
    hub.layout(BoxConstraints.tightFor(width: _stacked ? side : mid),
        parentUsesSize: true);
    var child = childAfter(hub);
    double measure(int count, double column) {
      double height = 0;
      for (int i = 0; i < count; i++) {
        final box = child!;
        box.layout(BoxConstraints.tightFor(width: column),
            parentUsesSize: true);
        height += box.size.height + (i == 0 ? 0 : _gap);
        child = childAfter(box);
      }
      return height;
    }

    final a = measure(left.length, side);
    final leftTitle = childAfter(hub)!.size.height;
    final firstRight = child!;
    final b = measure(right.length, other);
    final rightTitle = firstRight.size.height;
    final heading = math.max(leftTitle, rightTitle);
    final h = hub.size.height;
    final height = _stacked
        ? a + b + h + 2 * _gap
        : heading + math.max(math.max(a - leftTitle, b - rightTitle), h + _gap);
    size = constraints.constrain(Size(width, height));
    // Keep the hub within reach on a long list of peers.
    final band = math.min(480.0, size.height);
    _data(hub).offset = _stacked
        ? Offset(gutter, a + _gap)
        : Offset(
            side + lane, math.max(heading, (band + heading + _gap - h) / 2));
    child = childAfter(hub);
    void place(int count, double x, double y) {
      for (int i = 0; i < count; i++) {
        final box = child!;
        _data(box).offset = Offset(x, i == 0 && !_stacked ? 0 : y);
        y += box.size.height + _gap;
        child = childAfter(box);
      }
    }

    place(left.length, _stacked ? gutter : 0,
        _stacked ? 0 : math.max(0, (band - a + heading - leftTitle) / 2));
    place(
        right.length,
        _stacked ? gutter : width - other,
        _stacked
            ? a + h + 2 * _gap
            : math.max(0, (band - b + heading - rightTitle) / 2));
  }

  @override
  bool hitTestChildren(BoxHitTestResult result, {required Offset position}) =>
      defaultHitTestChildren(result, position: position);

  @override
  void paint(PaintingContext context, Offset offset) {
    final hub = firstChild!;
    final center = _data(hub).offset & hub.size;
    var child = childAfter(hub);
    defaultPaint(context, offset);
    final canvas = context.canvas;
    canvas.save();
    canvas.translate(offset.dx, offset.dy);
    for (final inbound in [true, false]) {
      final lines = inbound ? left : right;
      final count = lines.where((l) => l != ConnectionLine.none).length;
      int drawn = 0;
      for (final line in lines) {
        final box = child!;
        child = childAfter(box);
        if (line == ConnectionLine.none) continue;
        final peer = _data(box).offset & box.size;
        final Offset start, end;
        final curve = Path();
        if (_stacked) {
          final order = inbound ? count - 1 - drawn : drawn;
          final lane = 18.0 - 14 * order / math.max(count - 1, 2);
          final dy = center.height / 2 -
              14 -
              order * math.min(10.0, (center.height / 2 - 24) / count);
          final anchor = center.centerLeft.translate(0, inbound ? -dy : dy);
          start = inbound ? peer.centerLeft : anchor;
          end = (inbound ? anchor : peer.centerLeft).translate(-2, 0);
          curve
            ..moveTo(start.dx, start.dy)
            ..lineTo(lane + 5, start.dy)
            ..quadraticBezierTo(lane, start.dy, lane, start.dy + 5)
            ..lineTo(lane, end.dy - 5)
            ..quadraticBezierTo(lane, end.dy, lane + 5, end.dy)
            ..lineTo(end.dx, end.dy);
        } else {
          final shift = (drawn - (count - 1) / 2) *
              math.min(62.0, (center.height - 26) / count);
          start = inbound
              ? peer.centerRight
              : center.centerRight.translate(0, shift);
          end = inbound
              ? center.centerLeft.translate(-2, shift)
              : peer.centerLeft.translate(-2, 0);
          final span = (end.dx - start.dx) * .53;
          curve
            ..moveTo(start.dx, start.dy)
            ..cubicTo(start.dx + span, start.dy, end.dx - span, end.dy,
                end.dx - 5, end.dy)
            ..lineTo(end.dx, end.dy);
        }
        drawn++;
        final files = line.fileOnly;
        final paint = Paint()
          ..color = line == ConnectionLine.live ? live : muted
          ..strokeWidth = files ? 1.3 : 1.8
          ..strokeCap = StrokeCap.round
          ..style = PaintingStyle.stroke;
        if (line == ConnectionLine.waiting) {
          final metric = curve.computeMetrics().first;
          for (double x = 0; x < metric.length; x += 8) {
            canvas.drawPath(metric.extractPath(x, x + 3), paint);
          }
        } else {
          canvas.drawPath(curve, paint);
        }
        canvas.drawLine(end.translate(-5, -4), end, paint);
        canvas.drawLine(end.translate(-5, 4), end, paint);
        if (files) {
          paint.style = PaintingStyle.fill;
          canvas.drawRect(
              Rect.fromCenter(center: start, width: 5, height: 5), paint);
          _paintFileLink(
              canvas, line, start, end, peer, paint..color = background);
        } else {
          if (line == ConnectionLine.live) paint.style = PaintingStyle.fill;
          canvas.drawCircle(start, 3.6, paint);
        }
      }
    }
    canvas.restore();
  }

  void _paintFileLink(Canvas canvas, ConnectionLine line, Offset start,
      Offset end, Rect peer, Paint mask) {
    final span = end.dx - start.dx;
    final mid = _stacked
        ? peer.centerLeft.translate(-17, 0)
        : Offset.lerp(start, end, .5)!;
    final small = _stacked || span < 40;
    final side = small ? 16.0 : 18.0;
    final both = line == ConnectionLine.filesAndSync;
    final shift = !both
        ? Offset.zero
        : span >= 54
            ? const Offset(10, 0)
            : const Offset(0, 9);
    canvas.drawRRect(
        RRect.fromRectAndRadius(
            Rect.fromCenter(
                center: mid,
                width: side + 4 + shift.dx * 2,
                height: side + 4 + shift.dy * 2),
            Radius.circular(side / 2)),
        mask);
    if (line != ConnectionLine.sync) {
      paintFileGlyph(
          canvas,
          Rect.fromCenter(center: mid - shift, width: side, height: side),
          muted,
          ConnectionGlyph.folder);
    }
    if (line != ConnectionLine.files) {
      paintFileGlyph(
          canvas,
          Rect.fromCenter(center: mid + shift, width: side, height: side),
          muted,
          ConnectionGlyph.sync);
    }
  }
}
