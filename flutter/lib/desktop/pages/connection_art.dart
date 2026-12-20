import 'package:flutter/material.dart';
import '../../common/desk_tokens.dart';

enum ConnectionGlyph {
  monitor,
  notebook,
  tablet,
  server,
  local,
  signal,
  guard,
  eye,
  pointer,
  screen,
  terminal,
  folder,
  sync,
  pause,
  connected,
  pending
}

void paintFileGlyph(
    Canvas canvas, Rect bounds, Color color, ConnectionGlyph glyph) {
  canvas.save();
  canvas.translate(bounds.left, bounds.top);
  canvas.scale(bounds.width / 24);
  final pen = Paint()
    ..color = color
    ..style = PaintingStyle.stroke
    ..strokeCap = StrokeCap.round
    ..strokeJoin = StrokeJoin.round
    ..strokeWidth = 1.8;
  if (glyph == ConnectionGlyph.sync) {
    // Two matching arrowheads remain distinct from the line's direction arrow.
    final arc = Path()
      ..moveTo(2.5, 10.5)
      ..cubicTo(4, 2.2, 15.4, 0.2, 20.5, 7.7)
      ..moveTo(20.5, 3)
      ..lineTo(20.5, 8)
      ..lineTo(15.5, 8);
    pen.strokeWidth = 2.1;
    canvas.drawPath(arc, pen);
    canvas.translate(24, 24);
    canvas.scale(-1, -1);
    canvas.drawPath(arc, pen);
  } else {
    canvas.drawPath(
        Path()
          ..moveTo(2, 7)
          ..quadraticBezierTo(2, 4, 5, 4)
          ..lineTo(10, 4)
          ..lineTo(13, 7)
          ..lineTo(19, 7)
          ..quadraticBezierTo(22, 7, 22, 10)
          ..lineTo(22, 17)
          ..quadraticBezierTo(22, 20, 19, 20)
          ..lineTo(5, 20)
          ..quadraticBezierTo(2, 20, 2, 17)
          ..close()
          ..moveTo(2, 10)
          ..lineTo(22, 10),
        pen);
  }
  canvas.restore();
}

ConnectionGlyph deviceGlyph(String name,
    {String platform = '', bool server = false}) {
  final type = '$platform $name'.toLowerCase();
  if (type.contains('平板') ||
      type.contains('tablet') ||
      type.contains('ipad') ||
      type.contains('android') ||
      type.contains('ios ')) return ConnectionGlyph.tablet;
  if (type.contains('笔记本') ||
      type.contains('laptop') ||
      type.contains('notebook') ||
      type.contains('book')) return ConnectionGlyph.notebook;
  if (server || type.contains('服务器') || type.contains('server')) {
    return ConnectionGlyph.server;
  }
  return ConnectionGlyph.monitor;
}

class ConnectionIcon extends StatelessWidget {
  final ConnectionGlyph glyph;
  final Color? color;
  final double size;
  const ConnectionIcon(this.glyph, {this.size = 18, this.color, super.key});
  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    final ratio = switch (glyph) {
      ConnectionGlyph.local => 66 / 82,
      ConnectionGlyph.monitor ||
      ConnectionGlyph.notebook ||
      ConnectionGlyph.tablet ||
      ConnectionGlyph.server =>
        38 / 46,
      ConnectionGlyph.pending || ConnectionGlyph.connected => 12 / 32,
      _ => 1.0,
    };
    return CustomPaint(
        size: Size(size, size * ratio),
        painter: _GlyphPainter(glyph, color ?? p.muted, p.dark));
  }
}

class _GlyphPainter extends CustomPainter {
  final ConnectionGlyph glyph;
  final Color color;
  final bool dark;
  const _GlyphPainter(this.glyph, this.color, this.dark);
  @override
  bool shouldRepaint(_GlyphPainter old) =>
      glyph != old.glyph || color != old.color || dark != old.dark;
  @override
  void paint(Canvas canvas, Size size) {
    final pen = Paint()
      ..color = color
      ..style = PaintingStyle.stroke
      ..strokeJoin = StrokeJoin.round
      ..strokeCap = StrokeCap.round
      ..strokeWidth = 1.7;
    final fill = Paint();
    const cyan = DeskTokens.cyan;
    final mist = dark ? const Color(0xff255062) : const Color(0xffcef0f4);
    void box(double x, double y, double w, double h, double r, [Color? bg]) =>
        canvas.drawRRect(
            RRect.fromRectAndRadius(
                Rect.fromLTWH(x, y, w, h), Radius.circular(r)),
            bg == null ? pen : (fill..color = bg));
    void line(double x, double y, double a, double b) =>
        canvas.drawLine(Offset(x, y), Offset(a, b), pen);
    void scale(double units) => canvas.scale(size.width / units);
    canvas.save();
    switch (glyph) {
      case ConnectionGlyph.local:
        scale(82);
        pen.strokeWidth = 2.5;
        box(4, 4, 74, 49, 6);
        line(41, 53, 41, 62);
        line(27, 62, 55, 62);
        canvas.translate(26, 16.5);
        canvas.scale(30 / 34);
        NearDeskBrandMark.paintMark(canvas, color, DeskTokens.navy);
      case ConnectionGlyph.monitor:
      case ConnectionGlyph.notebook:
        scale(46);
        pen.strokeWidth = 2;
        if (glyph == ConnectionGlyph.notebook) {
          box(5.5, 4.5, 35, 25, 3);
          canvas.drawPath(
              Path()
                ..moveTo(2, 30)
                ..lineTo(44, 30)
                ..lineTo(42, 33)
                ..lineTo(4, 33)
                ..close(),
              pen);
          canvas.translate(8, 7.5);
          canvas.scale(30 / 32);
        } else {
          box(4, 3.5, 38, 25.5, 3);
          line(23, 29, 23, 34);
          line(15, 34.5, 31, 34.5);
          canvas.translate(7, 6.25);
        }
        box(0, 0, 32, 20, 1, mist);
        canvas.drawCircle(const Offset(23.5, 5.6), 2.7, fill..color = cyan);
        canvas.drawPath(
            Path()
              ..moveTo(0, 16)
              ..lineTo(10, 7)
              ..lineTo(23, 20)
              ..lineTo(0, 20)
              ..close(),
            fill);
        canvas.drawPath(
            Path()
              ..moveTo(12, 20)
              ..lineTo(21, 11)
              ..lineTo(26, 15)
              ..lineTo(32, 10)
              ..lineTo(32, 20)
              ..close(),
            fill..color = color);
      case ConnectionGlyph.tablet:
        scale(46);
        pen.strokeWidth = 2;
        box(11, 2, 24, 34, 3.5);
        box(14, 5, 18, 25, 1, mist);
        canvas.drawPath(
            Path()
              ..moveTo(14, 30)
              ..lineTo(14, 19)
              ..lineTo(20, 13)
              ..lineTo(32, 26)
              ..lineTo(32, 30)
              ..close(),
            fill..color = cyan);
        canvas.drawPath(
            Path()
              ..moveTo(16, 30)
              ..lineTo(32, 16)
              ..lineTo(32, 30)
              ..close(),
            fill..color = color);
        line(21, 33, 25, 33);
      case ConnectionGlyph.server:
        scale(46);
        pen.strokeWidth = 2;
        for (final y in [4.0, 21.0]) {
          box(4, y, 38, 13, 3.5);
          line(12, y + 6.5, 20, y + 6.5);
          canvas.drawCircle(Offset(34, y + 6.5), 2.4, fill..color = cyan);
        }
      case ConnectionGlyph.signal:
        scale(16);
        pen.strokeWidth = 2.3;
        for (double x = 2; x <= 14; x += 4) {
          line(x, 13, x, 11 - (x - 2) * .75);
        }
      case ConnectionGlyph.connected:
      case ConnectionGlyph.pending:
        scale(32);
        if (glyph == ConnectionGlyph.connected) {
          line(1, 6, 29, 6);
        } else {
          for (double x = 1; x < 29; x += 8) {
            line(x, 6, x + 3, 6);
          }
        }
        canvas.drawPath(
            Path()
              ..moveTo(25, 2)
              ..lineTo(30, 6)
              ..lineTo(25, 10),
            pen);
      case ConnectionGlyph.eye:
        scale(24);
        canvas.drawPath(
            Path()
              ..moveTo(1.5, 12)
              ..quadraticBezierTo(12, -4, 22.5, 12)
              ..quadraticBezierTo(12, 28, 1.5, 12)
              ..close(),
            pen);
        canvas.drawCircle(const Offset(12, 12), 3, pen);
      case ConnectionGlyph.pointer:
        scale(24);
        canvas.drawPath(
            Path()
              ..moveTo(4, 3)
              ..lineTo(20.5, 10)
              ..lineTo(13, 13)
              ..lineTo(10, 20.5)
              ..close(),
            pen);
        line(13, 13, 20, 20);
      case ConnectionGlyph.guard:
        scale(24);
        canvas.drawPath(
            Path()
              ..moveTo(12, 2)
              ..cubicTo(10, 4, 7, 5, 3, 6)
              ..lineTo(3, 12)
              ..quadraticBezierTo(3, 18, 12, 22)
              ..quadraticBezierTo(21, 18, 21, 12)
              ..lineTo(21, 6)
              ..quadraticBezierTo(15, 5, 12, 2)
              ..close()
              ..moveTo(8, 12)
              ..lineTo(11, 15)
              ..lineTo(16, 9),
            pen);
      case ConnectionGlyph.terminal:
        scale(24);
        box(2, 4, 20, 16, 2.5);
        canvas.drawPath(
            Path()
              ..moveTo(6.5, 9)
              ..lineTo(9.5, 12)
              ..lineTo(6.5, 15),
            pen);
        line(13, 15, 17, 15);
      case ConnectionGlyph.screen:
        scale(24);
        box(2, 3, 20, 14, 2.5);
        line(12, 17, 12, 21);
        line(7, 21, 17, 21);
      case ConnectionGlyph.folder:
      case ConnectionGlyph.sync:
        paintFileGlyph(canvas, Offset.zero & size, color, glyph);
      case ConnectionGlyph.pause:
        scale(24);
        pen.strokeWidth = 2.4;
        line(8, 5, 8, 19);
        line(16, 5, 16, 19);
    }
    canvas.restore();
  }
}
