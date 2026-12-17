import 'package:flutter/material.dart';
import '../../common.dart' show readableFileSize;
import '../desk_tokens.dart';

class TransferProgressBar extends StatelessWidget {
  final int? finished, total;
  final String? label;

  const TransferProgressBar(
      {super.key, required this.finished, required this.total, this.label});

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    final size = total;
    if (size == null || size <= 0 || finished == null) {
      return ClipRRect(
        borderRadius: BorderRadius.circular(999),
        child: LinearProgressIndicator(
          minHeight: 4,
          color: p.accent,
          backgroundColor: p.inset,
        ),
      );
    }
    final done = finished!.clamp(0, size);
    final percent = done * 100 ~/ size;
    final bytes =
        '${readableFileSize(done.toDouble())} / ${readableFileSize(size.toDouble())}';
    return Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
      Text(
        '${label == null ? '' : '$label '}$bytes · $percent%',
        style: DeskTokens.mono.copyWith(color: p.muted, fontSize: 11),
      ),
      const SizedBox(height: 5),
      ClipRRect(
        borderRadius: BorderRadius.circular(999),
        child: LinearProgressIndicator(
          value: done / size,
          minHeight: 5,
          color: p.accent,
          backgroundColor: p.inset,
          semanticsLabel: label ?? '文件传输',
          semanticsValue: '$percent%',
        ),
      ),
    ]);
  }
}
