import 'package:flutter/material.dart';
import 'package:flutter_hbb/common/desk_tokens.dart';
import 'workspace_data.dart';

IconData workspaceActionIcon(WorkspaceAction action) => switch (action) {
      WorkspaceAction.desktop => Icons.desktop_windows_outlined,
      WorkspaceAction.files => Icons.folder_open_outlined,
      WorkspaceAction.terminal => Icons.terminal_rounded,
    };

class WorkspaceAvatar extends StatelessWidget {
  final WorkspaceHost host;
  final VoidCallback onPressed;
  final double size;
  const WorkspaceAvatar(
      {required this.host, required this.onPressed, this.size = 42, super.key});

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    final platform = host.platform.toLowerCase();
    return Tooltip(
        message: '连接 ${host.name}',
        child: Material(
            color: p.accentSoft,
            borderRadius: BorderRadius.circular(11),
            child: InkWell(
              key: ValueKey('avatar-${host.id}'),
              onTap: onPressed,
              onDoubleTap: onPressed,
              borderRadius: BorderRadius.circular(11),
              child: Semantics(
                  button: true,
                  label: '连接 ${host.name}',
                  child: SizedBox(
                      width: size,
                      height: size,
                      child: Icon(
                          platform.contains('android') ||
                                  platform.contains('ios')
                              ? Icons.phone_android_outlined
                              : platform.contains('linux')
                                  ? Icons.dns_outlined
                                  : Icons.desktop_windows_outlined,
                          size: size * .48,
                          color: p.accent))),
            )));
  }
}

class WorkspaceStatus extends StatelessWidget {
  final WorkspaceHost host;
  const WorkspaceStatus({required this.host, super.key});
  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    final color = host.online == true
        ? p.accent
        : host.online == false
            ? p.muted
            : p.amber;
    return Row(mainAxisSize: MainAxisSize.min, children: [
      Container(
          width: 6,
          height: 6,
          decoration: BoxDecoration(color: color, shape: BoxShape.circle)),
      const SizedBox(width: 6),
      Text(host.status, style: TextStyle(color: color, fontSize: 11)),
    ]);
  }
}

class WorkspaceHostCard extends StatefulWidget {
  final WorkspaceHost host;
  final bool selected, fileMode;
  final VoidCallback onSelect, onFavorite, onDetails;
  final ValueChanged<WorkspaceAction> onOpen;
  const WorkspaceHostCard(
      {required this.host,
      required this.selected,
      required this.onSelect,
      required this.onFavorite,
      required this.onDetails,
      required this.onOpen,
      this.fileMode = false,
      super.key});
  @override
  State<WorkspaceHostCard> createState() => _WorkspaceHostCardState();
}

class _WorkspaceHostCardState extends State<WorkspaceHostCard> {
  bool _hover = false;
  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    final host = widget.host;
    return MouseRegion(
        onEnter: (_) => setState(() => _hover = true),
        onExit: (_) => setState(() => _hover = false),
        child: AnimatedContainer(
          key: ValueKey('host-${host.id}'),
          duration: MediaQuery.disableAnimationsOf(context)
              ? Duration.zero
              : const Duration(milliseconds: 140),
          decoration: BoxDecoration(
              color: p.surface,
              borderRadius: BorderRadius.circular(12),
              border: Border.all(
                  color: widget.selected
                      ? p.accent
                      : _hover
                          ? p.muted
                          : p.border),
              boxShadow: _hover
                  ? [
                      BoxShadow(
                          color: Colors.black.withOpacity(.04),
                          blurRadius: 14,
                          offset: const Offset(0, 5))
                    ]
                  : []),
          child: Material(
              color: Colors.transparent,
              borderRadius: BorderRadius.circular(12),
              child: InkWell(
                onTap: widget.onSelect,
                borderRadius: BorderRadius.circular(12),
                child: Padding(
                    padding: const EdgeInsets.all(18),
                    child: Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                          Row(children: [
                            WorkspaceAvatar(
                                host: host,
                                onPressed: () => widget.onOpen(widget.fileMode
                                    ? WorkspaceAction.files
                                    : WorkspaceAction.desktop)),
                            const Spacer(),
                            WorkspaceStatus(host: host),
                            const SizedBox(width: 8),
                            IconButton(
                                tooltip: host.favorite ? '取消收藏' : '收藏主机',
                                onPressed: widget.onFavorite,
                                constraints: const BoxConstraints(
                                    minWidth: 28, minHeight: 32),
                                padding: EdgeInsets.zero,
                                icon: Icon(
                                    host.favorite
                                        ? Icons.star_rounded
                                        : Icons.star_border_rounded,
                                    size: 18,
                                    color: host.favorite ? p.amber : p.muted)),
                          ]),
                          const SizedBox(height: 15),
                          Tooltip(
                              message: host.name,
                              child: Text(host.name,
                                  maxLines: 1,
                                  overflow: TextOverflow.ellipsis,
                                  style: TextStyle(
                                      fontSize: 19,
                                      fontWeight: FontWeight.w600,
                                      letterSpacing: -.2,
                                      color: p.text))),
                          const SizedBox(height: 4),
                          Text(
                              host.hostname.isNotEmpty &&
                                      host.hostname != host.name
                                  ? host.hostname
                                  : host.platform.isEmpty
                                      ? '远程主机'
                                      : host.platform,
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                              style: TextStyle(fontSize: 11, color: p.muted)),
                          const SizedBox(height: 18),
                          Row(children: [
                            Icon(Icons.lan_outlined, size: 13, color: p.muted),
                            const SizedBox(width: 7),
                            Expanded(
                                child: Tooltip(
                                    message: host.addresses.isEmpty
                                        ? '尚无 IP 记录'
                                        : host.addresses,
                                    child: Text(host.address,
                                        maxLines: 1,
                                        overflow: TextOverflow.ellipsis,
                                        style: DeskTokens.mono
                                            .copyWith(color: p.muted)))),
                          ]),
                          const SizedBox(height: 8),
                          Row(children: [
                            Text('ID',
                                style: TextStyle(
                                    fontSize: 10,
                                    fontWeight: FontWeight.w600,
                                    color: p.muted)),
                            const SizedBox(width: 10),
                            Expanded(
                                child: Text(host.id,
                                    maxLines: 1,
                                    overflow: TextOverflow.ellipsis,
                                    style: DeskTokens.mono
                                        .copyWith(color: p.muted))),
                            InkWell(
                                onTap: widget.onDetails,
                                child: Tooltip(
                                    message: '主机详情',
                                    child: Icon(Icons.info_outline,
                                        size: 16, color: p.muted))),
                          ]),
                          Padding(
                              padding: const EdgeInsets.symmetric(vertical: 15),
                              child: Divider(height: 1, color: p.border)),
                          Row(children: [
                            Expanded(
                                child: SizedBox(
                                    height: 35,
                                    child: TextButton.icon(
                                        key: ValueKey('primary-${host.id}'),
                                        style: TextButton.styleFrom(
                                            backgroundColor: p.accentSoft,
                                            foregroundColor: p.accent,
                                            padding: const EdgeInsets.symmetric(
                                                horizontal: 8),
                                            shape: RoundedRectangleBorder(
                                                borderRadius:
                                                    BorderRadius.circular(7))),
                                        onPressed: () => widget.onOpen(widget.fileMode
                                            ? WorkspaceAction.files
                                            : WorkspaceAction.desktop),
                                        icon: Icon(widget.fileMode ? Icons.folder_open : Icons.north_east,
                                            size: 15),
                                        label: Text(
                                            widget.fileMode ? '打开文件' : '连接桌面',
                                            style: const TextStyle(
                                                fontSize: 12,
                                                fontWeight: FontWeight.w600))))),
                            const SizedBox(width: 8),
                            IconButton(
                                key: ValueKey('files-${host.id}'),
                                tooltip: '文件管理',
                                onPressed: () =>
                                    widget.onOpen(WorkspaceAction.files),
                                icon: Icon(Icons.folder_open_outlined,
                                    size: 18, color: p.muted),
                                constraints: const BoxConstraints(
                                    minWidth: 32, minHeight: 35),
                                padding: EdgeInsets.zero),
                            IconButton(
                                key: ValueKey('terminal-${host.id}'),
                                tooltip: '远程终端',
                                onPressed: () =>
                                    widget.onOpen(WorkspaceAction.terminal),
                                icon: Icon(Icons.terminal,
                                    size: 18, color: p.muted),
                                constraints: const BoxConstraints(
                                    minWidth: 32, minHeight: 35),
                                padding: EdgeInsets.zero),
                          ]),
                        ])),
              )),
        ));
  }
}

class WorkspaceHostRow extends StatelessWidget {
  final WorkspaceHost host;
  final bool selected, fileMode;
  final VoidCallback onSelect, onFavorite, onDetails;
  final ValueChanged<WorkspaceAction> onOpen;
  const WorkspaceHostRow(
      {required this.host,
      required this.selected,
      required this.onSelect,
      required this.onFavorite,
      required this.onDetails,
      required this.onOpen,
      this.fileMode = false,
      super.key});

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    return Material(
      key: ValueKey('host-${host.id}'),
      color: p.surface,
      shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(10),
          side: BorderSide(color: selected ? p.accent : p.border)),
      child: InkWell(
        onTap: onSelect,
        borderRadius: BorderRadius.circular(10),
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 14),
          child: Row(children: [
            WorkspaceAvatar(
                host: host, onPressed: () => onOpen(fileMode ? WorkspaceAction.files : WorkspaceAction.desktop)),
            const SizedBox(width: 14),
            Expanded(
                child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                  Text(host.name,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                          fontSize: 16,
                          fontWeight: FontWeight.w600,
                          color: p.text)),
                  const SizedBox(height: 5),
                  Tooltip(
                      message: '${host.addresses} · ${host.id}',
                      child: Text('${host.address} · ${host.id}',
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: DeskTokens.mono
                              .copyWith(color: p.muted, fontSize: 11))),
                ])),
            const SizedBox(width: 10),
            WorkspaceStatus(host: host),
            const SizedBox(width: 10),
            IconButton(
                tooltip: host.favorite ? '取消收藏' : '收藏主机',
                onPressed: onFavorite,
                icon: Icon(
                    host.favorite
                        ? Icons.star_rounded
                        : Icons.star_border_rounded,
                    color: host.favorite ? p.amber : p.muted,
                    size: 18),
                constraints: const BoxConstraints(minWidth: 32, minHeight: 36),
                padding: EdgeInsets.zero),
            for (final action in WorkspaceAction.values)
              IconButton(
                  key: ValueKey('${action.name}-${host.id}'),
                  tooltip: workspaceActionLabel(action),
                  onPressed: () => onOpen(action),
                  icon: Icon(workspaceActionIcon(action),
                      color: p.accent, size: 18),
                  constraints:
                      const BoxConstraints(minWidth: 32, minHeight: 36),
                  padding: EdgeInsets.zero),
            IconButton(
                tooltip: '主机详情',
                onPressed: onDetails,
                icon: Icon(Icons.info_outline, color: p.muted, size: 17),
                constraints: const BoxConstraints(minWidth: 32, minHeight: 36),
                padding: EdgeInsets.zero),
          ]),
        ),
      ),
    );
  }
}
