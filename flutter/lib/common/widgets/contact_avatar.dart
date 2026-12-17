import 'package:flutter/material.dart';
import '../desk_tokens.dart';
import '../../desktop/pages/workspace_data.dart';

/// Refined monogram avatar with subtle neutral/architectural tones so each
/// computer in the list is immediately distinguishable at a glance.
class ContactAvatar extends StatelessWidget {
  final WorkspaceHost host;
  final double size;
  final int unread;
  final bool attention;
  const ContactAvatar({
    required this.host,
    this.size = 38,
    this.unread = 0,
    this.attention = false,
    super.key,
  });

  String _initial() {
    final trimmed = host.name.trim();
    if (trimmed.isEmpty) return 'N';
    return trimmed.characters.first.toUpperCase();
  }

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    final bg = p.dark ? const Color(0xFF26262E) : const Color(0xFFE9E9EE);
    final fg = p.dark ? const Color(0xFFF4F4F6) : const Color(0xFF18181B);
    final borderColor =
        p.dark ? const Color(0xFF34343F) : const Color(0xFFDDDDE4);
    final statusColor = host.online == true
        ? p.success
        : host.online == false
            ? (p.dark ? const Color(0xFF52525B) : const Color(0xFFB4B4BE))
            : p.amber;
    final linux = host.platform.toLowerCase().contains('linux');
    return Semantics(
      label: '${host.name}，${host.status}${unread > 0 ? '，$unread 条未读' : ''}',
      child: SizedBox(
        width: size + 2,
        height: size + 2,
        child: Stack(clipBehavior: Clip.none, children: [
          Container(
            width: size,
            height: size,
            alignment: Alignment.center,
            decoration: BoxDecoration(
              color: bg,
              borderRadius: BorderRadius.circular(size * .28),
              border: Border.all(color: borderColor),
            ),
            child: linux
                ? Icon(Icons.terminal_rounded, size: size * .46, color: fg)
                : Text(
                    _initial(),
                    style: TextStyle(
                      color: fg,
                      fontSize: size * .41,
                      fontWeight: FontWeight.w600,
                      height: 1.0,
                    ),
                  ),
          ),
          Positioned(
            right: -1,
            bottom: -1,
            child: Container(
              width: 11,
              height: 11,
              decoration: BoxDecoration(
                shape: BoxShape.circle,
                color: statusColor,
                border: Border.all(color: p.background, width: 2),
              ),
            ),
          ),
          if (unread > 0)
            Positioned(
              right: -5,
              top: -5,
              child: Container(
                constraints:
                    const BoxConstraints(minWidth: 18, minHeight: 18),
                alignment: Alignment.center,
                padding: const EdgeInsets.symmetric(horizontal: 5),
                decoration: BoxDecoration(
                  color: attention ? p.amber : p.danger,
                  borderRadius: BorderRadius.circular(999),
                  border: Border.all(color: p.background, width: 1.8),
                ),
                child: Text(
                  unread > 99 ? '99+' : '$unread',
                  style: const TextStyle(
                    color: Colors.white,
                    fontSize: 9.5,
                    fontWeight: FontWeight.w700,
                    height: 1.1,
                  ),
                ),
              ),
            ),
        ]),
      ),
    );
  }
}
