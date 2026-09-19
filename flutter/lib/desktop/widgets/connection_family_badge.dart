import 'package:flutter/material.dart';

class ConnectionFamilyBadge extends StatelessWidget {
  const ConnectionFamilyBadge({super.key, required this.streamType});

  final String streamType;

  @override
  Widget build(BuildContext context) {
    final family = streamType == 'IPv6' || streamType.endsWith('/IPv6')
        ? 'IPv6'
        : streamType.endsWith('/IPv4')
            ? 'IPv4'
            : null;
    if (family == null) return const SizedBox.shrink();
    final color = Theme.of(context).colorScheme.onSurface;
    return Padding(
      padding: const EdgeInsets.only(left: 4, right: 4),
      child: Text(
        family,
        style: TextStyle(fontSize: 10, color: color.withAlpha(180)),
        maxLines: 1,
      ),
    );
  }
}
