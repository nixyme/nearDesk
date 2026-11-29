import 'package:flutter/material.dart';
import '../../common.dart' show readableFileSize;

class TransferProgressBar extends StatelessWidget {
  final int? finished, total;
  final String? label;

  const TransferProgressBar({super.key, required this.finished, required this.total, this.label});

  @override
  Widget build(BuildContext context) {
    final size = total;
    if (size == null || size <= 0 || finished == null) {
      return const LinearProgressIndicator(minHeight: 3);
    }
    final done = finished!.clamp(0, size);
    final percent = done * 100 ~/ size;
    final bytes = '${readableFileSize(done.toDouble())} / ${readableFileSize(size.toDouble())}';
    return Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
      Text('${label == null ? '' : '$label '}$bytes · $percent%',
          style: Theme.of(context).textTheme.bodySmall),
      const SizedBox(height: 3),
      LinearProgressIndicator(value: done / size, minHeight: 3,
          semanticsLabel: label ?? '文件传输', semanticsValue: '$percent%'),
    ]);
  }
}
