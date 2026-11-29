import 'package:flutter/material.dart';
import '../desk_tokens.dart';
import '../../desktop/pages/workspace_data.dart';

class ContactAvatar extends StatelessWidget {
  final WorkspaceHost host;
  final double size;
  final int unread;
  final bool attention;
  const ContactAvatar(
      {required this.host,
      this.size = 46,
      this.unread = 0,
      this.attention = false,
      super.key});
  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    const colors = [
      Color(0xFFDCEAE5),
      Color(0xFFE4E6F2),
      Color(0xFFF0E4D8),
      Color(0xFFDDEAF0)
    ];
    final index = host.id.codeUnits.fold(0, (a, b) => a + b) % colors.length;
    return Semantics(
        label: '${host.name}，${host.status}${unread > 0 ? '，$unread 条未读' : ''}',
        child: SizedBox(
            width: size + 4,
            height: size + 4,
            child: Stack(clipBehavior: Clip.none, children: [
              Container(
                  width: size,
                  height: size,
                  alignment: Alignment.center,
                  decoration: BoxDecoration(
                      color: p.dark ? p.inset : colors[index],
                      borderRadius: BorderRadius.circular(size * .28),
                      border: Border.all(color: p.border.withOpacity(.6))),
                  child: Icon(
                      host.platform.toLowerCase().contains('linux')
                          ? Icons.terminal_rounded
                          : Icons.desktop_windows_outlined,
                      size: size * .47,
                      color: p.dark ? p.text : const Color(0xFF405D55))),
              Positioned(
                  right: 1,
                  bottom: 1,
                  child: Container(
                      width: 12,
                      height: 12,
                      decoration: BoxDecoration(
                          shape: BoxShape.circle,
                          color: host.online == true
                              ? const Color(0xFF3BA981)
                              : host.online == false
                                  ? const Color(0xFFA9B2B0)
                                  : const Color(0xFFD5B36B),
                          border: Border.all(color: p.surface, width: 2)))),
              if (unread > 0)
                Positioned(
                    right: -5,
                    top: -5,
                    child: Container(
                        constraints:
                            const BoxConstraints(minWidth: 20, minHeight: 20),
                        alignment: Alignment.center,
                        padding: const EdgeInsets.symmetric(horizontal: 5),
                        decoration: BoxDecoration(
                            color: attention
                                ? const Color(0xFFC46B36)
                                : const Color(0xFFD85554),
                            borderRadius: BorderRadius.circular(12),
                            border: Border.all(color: p.surface, width: 2)),
                        child: Text(unread > 99 ? '99+' : '$unread',
                            style: const TextStyle(
                                color: Colors.white,
                                fontSize: 10,
                                fontWeight: FontWeight.w700)))),
            ])));
  }
}
