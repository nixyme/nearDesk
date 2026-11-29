import 'package:flutter/material.dart';

/// The avatar opens its peer; the surrounding card can still select or show a menu.
class PeerAvatarButton extends StatelessWidget {
  final Widget child;
  final VoidCallback onPressed;
  final String label;

  const PeerAvatarButton({
    required this.child,
    required this.onPressed,
    required this.label,
    super.key,
  });

  @override
  Widget build(BuildContext context) => Tooltip(
        message: label,
        child: Semantics(
          button: true,
          label: label,
          child: InkWell(
            onTap: onPressed,
            // A double click remains one connection, not two single-click launches.
            onDoubleTap: onPressed,
            child: child,
          ),
        ),
      );
}
