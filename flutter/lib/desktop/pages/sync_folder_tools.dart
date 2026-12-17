import 'dart:convert';
import 'dart:io';
import 'package:flutter/material.dart';
import 'package:flutter_hbb/common/desk_tokens.dart';
import 'package:path/path.dart' as path;

Future<String> readSyncRules(String root) async {
  final file = File(path.join(root, '.sync-ignore'));
  final type = await FileSystemEntity.type(file.path, followLinks: false);
  if (type == FileSystemEntityType.notFound) return '';
  if (type != FileSystemEntityType.file || await file.length() > 256 * 1024) {
    throw const FormatException('排除规则需要是 256 KiB 以内的普通文本文件');
  }
  return file.readAsString();
}

Future<void> saveSyncRules(String root, String original, String edited) async {
  if (original == edited) return;
  if (utf8.encode(edited).length > 256 * 1024) throw const FormatException('排除规则超过 256 KiB');
  final dir = await Directory(root).createTemp('.sync-partial-rules-');
  final temp = File(path.join(dir.path, 'rules'));
  try {
    await temp.writeAsString(edited, flush: true);
    if (await readSyncRules(root) != original) throw StateError('规则已在别处修改，请重新打开编辑器');
    await temp.rename(path.join(root, '.sync-ignore'));
  } finally {
    if (await temp.exists()) await temp.delete();
    await dir.delete();
  }
}

Future<void> editSyncRules(BuildContext context, String root) async {
  final original = await readSyncRules(root);
  if (!context.mounted) return;
  var edited = original;
  final value = await showDialog<String>(
      context: context,
      builder: (dialog) {
        final p = DeskPalette.of(dialog);
        return AlertDialog(
          title: const DeskSectionHeading(Icons.filter_list, '同步排除规则',
              subtitle: '每行填写一条通配符或路径规则，保存为目录中的 .sync-ignore。'),
          content: SizedBox(
              width: 540,
              child: TextFormField(
                  initialValue: original,
                  minLines: 6,
                  maxLines: 14,
                  style: DeskTokens.mono.copyWith(color: p.text, fontSize: 13),
                  onChanged: (v) => edited = v,
                  decoration: const InputDecoration(
                      labelText: '每行一个规则',
                      hintText: '*.tmp\nbuild/\n.git/'))),
          actions: [
            TextButton(
                onPressed: () => Navigator.pop(dialog),
                child: const Text('取消')),
            FilledButton(
                onPressed: () => Navigator.pop(dialog, edited),
                child: const Text('保存')),
          ],
        );
      });
  if (value != null) await saveSyncRules(root, original, value);
}

final _conflictSuffix = RegExp(r'\.sync-conflict-[a-zA-Z0-9_-]{0,32}-\d{8}-\d{6}(?:-\d+)?(?=\.|$)');

Future<List<File>> syncConflictFiles(String root) async {
  final pending = [Directory(root)];
  final files = <File>[];
  while (pending.isNotEmpty) {
    await for (final entry in pending.removeLast().list(followLinks: false)) {
      final name = path.basename(entry.path);
      if (entry is Directory && name != '.neardesk-history' && !name.contains('.sync-partial-')) {
        pending.add(entry);
      } else if (entry is File && _conflictSuffix.hasMatch(name)) {
        files.add(entry);
      }
    }
  }
  return files..sort((a, b) => a.path.compareTo(b.path));
}

Future<String> _preview(File file) async {
  final type = await FileSystemEntity.type(file.path, followLinks: false);
  if (type != FileSystemEntityType.file) return '此版本已移除或无法读取';
  final handle = await file.open();
  try {
    final size = await handle.length();
    final data = await handle.read(64 * 1024);
    final metadata = '$size B';
    if (data.contains(0)) return metadata;
    try {
      final text = utf8.decode(data, allowMalformed: size > data.length);
      return size > data.length ? '$metadata · 前 64 KiB\n$text' : '$metadata\n$text';
    } on FormatException {
      return metadata;
    }
  } finally {
    await handle.close();
  }
}

Future<void> showSyncConflicts(BuildContext context, String root) async {
  final files = await syncConflictFiles(root);
  if (!context.mounted) return;
  await showDialog<void>(
      context: context,
      builder: (dialog) {
        final p = DeskPalette.of(dialog);
        return AlertDialog(
          title: const DeskSectionHeading(Icons.compare_arrows, '冲突副本',
              subtitle: '点击条目可对比当前版本与冲突副本内容。'),
          content: SizedBox(
              width: 600,
              height: 340,
              child: files.isEmpty
                  ? Center(
                      child: Column(mainAxisSize: MainAxisSize.min, children: [
                        DeskIconTile(Icons.check_circle_outline,
                            size: 44, color: p.muted),
                        const SizedBox(height: 12),
                        Text('本机目录没有冲突副本',
                            style: TextStyle(
                                color: p.text,
                                fontSize: 14,
                                fontWeight: FontWeight.w600)),
                      ]),
                    )
                  : ListView.separated(
                      itemCount: files.length,
                      separatorBuilder: (_, __) => const SizedBox(height: 8),
                      itemBuilder: (_, index) {
                        final copy = files[index];
                        final rel = path.relative(copy.path, from: root);
                        return Container(
                          decoration: BoxDecoration(
                            color: p.surfaceAlt,
                            borderRadius: BorderRadius.circular(10),
                            border: Border.all(color: p.border),
                          ),
                          child: ListTile(
                              dense: true,
                              leading: const DeskIconTile(
                                  Icons.description_outlined,
                                  size: 32),
                              title: Text(rel,
                                  style: DeskTokens.mono.copyWith(
                                      color: p.text, fontSize: 12.5)),
                              trailing: Icon(Icons.compare_arrows,
                                  size: 18, color: p.muted),
                              onTap: () {
                                final name = path
                                    .basename(copy.path)
                                    .replaceFirst(_conflictSuffix, '');
                                final result = Future.wait([
                                  _preview(File(path.join(copy.parent.path, name))),
                                  _preview(copy)
                                ]);
                                showDialog<void>(
                                    context: dialog,
                                    builder: (compare) {
                                      final cp = DeskPalette.of(compare);
                                      return AlertDialog(
                                        title: DeskSectionHeading(
                                            Icons.compare_arrows, name),
                                        content: SizedBox(
                                            width: 760,
                                            height: 420,
                                            child: FutureBuilder<List<String>>(
                                                future: result,
                                                builder: (_, snapshot) {
                                                  if (snapshot.hasError) {
                                                    return SelectableText(
                                                        '${snapshot.error}');
                                                  }
                                                  final values = snapshot.data;
                                                  if (values == null) {
                                                    return const Center(
                                                        child:
                                                            CircularProgressIndicator());
                                                  }
                                                  return Row(
                                                      crossAxisAlignment:
                                                          CrossAxisAlignment
                                                              .stretch,
                                                      children: [
                                                        for (var i = 0;
                                                            i < 2;
                                                            i++) ...[
                                                          if (i > 0)
                                                            const SizedBox(
                                                                width: 12),
                                                          Expanded(
                                                              child: Container(
                                                            padding:
                                                                const EdgeInsets
                                                                    .all(12),
                                                            decoration:
                                                                BoxDecoration(
                                                              color:
                                                                  cp.surfaceAlt,
                                                              borderRadius:
                                                                  BorderRadius
                                                                      .circular(
                                                                          10),
                                                              border: Border.all(
                                                                  color:
                                                                      cp.border),
                                                            ),
                                                            child: Column(
                                                              crossAxisAlignment:
                                                                  CrossAxisAlignment
                                                                      .stretch,
                                                              children: [
                                                                Text(
                                                                    i == 0
                                                                        ? '当前版本'
                                                                        : '冲突副本',
                                                                    style: TextStyle(
                                                                        color: cp
                                                                            .text,
                                                                        fontSize:
                                                                            13,
                                                                        fontWeight:
                                                                            FontWeight.w600)),
                                                                Padding(
                                                                    padding: const EdgeInsets
                                                                        .symmetric(
                                                                        vertical:
                                                                            8),
                                                                    child: Divider(
                                                                        height:
                                                                            1,
                                                                        color: cp
                                                                            .border)),
                                                                Expanded(
                                                                    child: SingleChildScrollView(
                                                                        child: SelectableText(
                                                                            values[i],
                                                                            style: DeskTokens.mono.copyWith(
                                                                                color: cp.text,
                                                                                fontSize: 12,
                                                                                height: 1.5)))),
                                                              ],
                                                            ),
                                                          )),
                                                        ],
                                                      ]);
                                                })),
                                        actions: [
                                          TextButton(
                                              onPressed: () =>
                                                  Navigator.pop(compare),
                                              child: const Text('关闭'))
                                        ],
                                      );
                                    });
                              }),
                        );
                      })),
          actions: [
            TextButton(
                onPressed: () => Navigator.pop(dialog),
                child: const Text('关闭'))
          ],
        );
      });
}
