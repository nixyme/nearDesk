import 'package:desktop_drop/desktop_drop.dart';
import 'package:flutter/material.dart';
import 'package:flutter_hbb/common/desk_tokens.dart';

/// desktop_drop handles native OS file drops, including Explorer directories.
class WorkspaceFileDrop extends StatefulWidget {
  final Widget child;
  final String name;
  final bool verificationRequired;
  final ValueChanged<List<String>> onPaths;
  const WorkspaceFileDrop(
      {required this.child,
      required this.name,
      required this.onPaths,
      this.verificationRequired = false,
      super.key});
  @override
  State<WorkspaceFileDrop> createState() => _WorkspaceFileDropState();
}

class _WorkspaceFileDropState extends State<WorkspaceFileDrop> {
  bool _hover = false;
  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    final label = widget.verificationRequired ? '验证后即可发送' : '松开发送到 ${widget.name}';
    return DropTarget(
      enable: TickerMode.of(context) && (ModalRoute.of(context)?.isCurrent ?? true),
      onDragEntered: (_) => setState(() => _hover = true),
      onDragExited: (_) => setState(() => _hover = false),
      onDragDone: (details) {
        setState(() => _hover = false);
        final paths = details.files
            .map((file) => file.path)
            .where((p) => p.isNotEmpty)
            .toList();
        if (paths.isNotEmpty) widget.onPaths(paths);
      },
      child: Stack(children: [
        widget.child,
        if (_hover)
          Positioned.fill(
              child: IgnorePointer(
                  child: Container(
                      decoration: BoxDecoration(
                          color: p.accentSoft.withOpacity(.96),
                          border: Border.all(color: p.accent, width: 2),
                          borderRadius: BorderRadius.circular(12)),
                      padding: const EdgeInsets.all(16),
                      child: LayoutBuilder(builder:(context,bounds) {
                        if(bounds.maxHeight < 100) {
                          return Row(children:[
                            Icon(Icons.file_upload_outlined,color:p.accent,size:20),
                            const SizedBox(width:8),
                            Expanded(child:Text(label,maxLines:2,overflow:TextOverflow.ellipsis,
                              style:TextStyle(color:p.accent,fontSize:12,fontWeight:FontWeight.w600))),
                          ]);
                        }
                        return Column(mainAxisAlignment:MainAxisAlignment.center,children:[
                          Icon(Icons.file_upload_outlined,color:p.accent,size:30),
                          const SizedBox(height:8),
                          Text(label,textAlign:TextAlign.center,
                            style:TextStyle(color:p.accent,fontWeight:FontWeight.w600)),
                          const SizedBox(height:5),
                          Text(widget.verificationRequired ? '松开以验证这台电脑' : '文件或文件夹 · 保存到对方接收目录',textAlign:TextAlign.center,
                            style:TextStyle(color:p.muted,fontSize:11)),
                        ]);
                      })))),
      ]),
    );
  }
}
