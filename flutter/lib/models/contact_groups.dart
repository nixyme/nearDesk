import 'dart:convert';
import 'package:flutter/foundation.dart';

const contactGroupsOption = 'workspace-contact-groups-v1';

class ContactGroups {
  final bool grouped;
  final List<String> names;
  final Map<String, String> members;
  const ContactGroups(
      {this.grouped = false, this.names = const [], this.members = const {}});
  factory ContactGroups.decode(String raw) {
    if (raw.isEmpty) return const ContactGroups();
    final data = jsonDecode(raw) as Map;
    final names = (data['groups'] as List).cast<String>();
    final members = Map<String, String>.from(data['members'] as Map);
    if (names.length > 100 ||
        names.toSet().length != names.length ||
        names.any((n) => n.trim() != n || n.isEmpty || n.length > 40) ||
        members.length > 5000 ||
        members.values.any((n) => !names.contains(n))) {
      throw const FormatException('联系人分组数据无效');
    }
    return ContactGroups(
        grouped: data['grouped'] == true, names: names, members: members);
  }
  String encode() =>
      jsonEncode({'grouped': grouped, 'groups': names, 'members': members});
  String group(String peer) => members[peer] ?? '';
  ContactGroups display(bool value) =>
      ContactGroups(grouped: value, names: names, members: members);
  ContactGroups rename(String? previous, String name) {
    name = name.trim();
    if (name.isEmpty ||
        name.length > 40 ||
        (name != previous && names.contains(name))) {
      throw const FormatException('分组名称需唯一，长度为 1–40 个字符');
    }
    if (previous != null && !names.contains(previous)) {
      throw const FormatException('分组已不存在');
    }
    return ContactGroups(
        grouped: grouped,
        names: previous == null
            ? [...names, name]
            : names.map((n) => n == previous ? name : n).toList(),
        members: members.map(
            (peer, group) => MapEntry(peer, group == previous ? name : group)));
  }

  ContactGroups remove(String name) => ContactGroups(
      grouped: grouped,
      names: names.where((n) => n != name).toList(),
      members: Map.fromEntries(members.entries.where((e) => e.value != name)));
  ContactGroups assign(String peer, String name) {
    if (name.isNotEmpty && !names.contains(name)) {
      throw const FormatException('分组已不存在');
    }
    final next = {...members}..remove(peer);
    if (name.isNotEmpty) next[peer] = name;
    return ContactGroups(grouped: grouped, names: names, members: next);
  }
}

/// Publish only persisted changes. Queue edits so rapid menu actions cannot lose assignments.
class ContactGroupsStore extends ChangeNotifier {
  final Future<String> Function() read;
  final Future<void> Function(String) write;
  ContactGroups value = const ContactGroups();
  bool loaded = false, _disposed = false;
  String? error;
  Future<void> _queue = Future.value();
  ContactGroupsStore({required this.read, required this.write});
  Future<void> load() async {
    try {
      value = ContactGroups.decode(await read());
      loaded = true;
      error = null;
    } catch (e) {
      error = '无法读取分组：$e';
    }
    if (!_disposed) notifyListeners();
  }

  Future<void> edit(ContactGroups Function(ContactGroups) change) {
    final work = _queue.then((_) async {
      if (!loaded) throw StateError('分组尚未加载，请重试');
      final next = change(value);
      // Validate the full persisted form, including its limits.
      ContactGroups.decode(next.encode());
      await write(next.encode());
      value = next;
      error = null;
      if (!_disposed) notifyListeners();
    });
    _queue = work.catchError((Object e) {
      error = '分组保存失败：$e';
      if (!_disposed) notifyListeners();
    });
    return work;
  }

  @override
  void dispose() {
    _disposed = true;
    super.dispose();
  }
}
