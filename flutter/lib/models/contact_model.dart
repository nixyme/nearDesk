import '../desktop/pages/workspace_data.dart';

const contactSeenOption = 'workspace-conversation-seen-v1';
const contactMuteOption = 'workspace-conversation-muted';

class ContactMessage {
  final String id, direction, kind, text, status;
  final String? transferStatus, averageLabel;
  final int timestamp, size;
  final int? finishedBytes;
  final bool paused;
  final List<String> items;
  const ContactMessage(
      {required this.id,
      required this.direction,
      required this.kind,
      required this.text,
      required this.status,
      required this.timestamp,
      this.transferStatus,
      this.averageLabel,
      this.size = 0,
      this.finishedBytes,
      this.paused = false,
      this.items = const []});
  factory ContactMessage.fromJson(Map<String, dynamic> value,
          {String? transferStatus,
          String? transferResult,
          String? averageLabel,
          int? finishedBytes,
          int? totalBytes,
          bool paused = false}) =>
      ContactMessage(
          id: value['id'] as String? ?? '',
          direction: value['dir'] as String? ?? '',
          kind: value['kind'] as String? ?? '',
          text: value['text'] as String? ?? '',
          status: value['dir'] == 'out' &&
                  value['status'] == 'sending' &&
                  transferResult != null
              ? transferResult
              : value['status'] as String? ?? '',
          transferStatus:
              value['status'] == 'failed' && transferResult != 'failed'
                  ? null
                  : transferStatus,
          averageLabel: averageLabel,
          timestamp: (value['ts'] as num?)?.toInt() ?? 0,
          size: totalBytes ?? (value['size'] as num?)?.toInt() ?? 0,
          finishedBytes: finishedBytes,
          paused: paused,
          items: (value['items'] as List? ?? const [])
              .whereType<String>()
              .toList());
  bool get outgoing => direction == 'out';
  bool get attachment => const {'file', 'folder', 'screenshot'}.contains(kind);
  bool get message => kind == 'text' || kind == 'markdown';
  bool get alert =>
      const {'failed', 'interrupted', 'need_approval'}.contains(status);
  DateTime get time => DateTime.fromMillisecondsSinceEpoch(timestamp);
  String get preview => message
      ? text
      : attachment
          ? '${kind == 'folder' ? '[文件夹]' : '[文件]'} ${items.join('、')}'
          : text.isNotEmpty
              ? text
              : '主机事件';
  String get statusLabel => switch (status) {
        'queued' => '待发送',
        'awaiting_receipt' => '等待送达回执',
        'unconfirmed' => '旧版对端无法确认送达',
        'sending' => transferStatus ?? '等待发送结果',
        'sent' => message
            ? '已送达对方'
            : averageLabel == null
                ? '已发送'
                : '已发送 · $averageLabel',
        'received' => '已接收',
        'receiving' => transferStatus ?? '接收中',
        'failed' => transferStatus ?? '失败',
        'canceled' => '已取消',
        'interrupted' => '已中断',
        'need_approval' => '待处理',
        'requested' => '已发起',
        'completed' => '已完成',
        _ => status,
      };
}

class ContactSummary {
  final int unread;
  final bool attention, muted;
  final ContactMessage? latest;
  const ContactSummary(
      {this.unread = 0,
      this.attention = false,
      this.muted = false,
      this.latest});
  factory ContactSummary.fromJson(Map<String, dynamic> value) => ContactSummary(
      unread: (value['unread'] as num?)?.toInt() ?? 0,
      attention: value['attention'] == true,
      muted: value['muted'] == true,
      latest: value['latest'] is Map
          ? ContactMessage.fromJson(Map<String, dynamic>.from(value['latest']))
          : null);
  int get badge => muted ? 0 : unread;
}

Map<String, dynamic> contactHostJson(WorkspaceHost host) => {
      'id': host.id,
      'name': host.name,
      'hostname': host.hostname,
      'addresses': host.addresses,
      'platform': host.platform,
      'online': host.online,
      'favorite': host.favorite,
      'requires_verification': host.requiresVerification,
    };
WorkspaceHost contactHostFromJson(Map<String, dynamic> value) => WorkspaceHost(
    id: value['id'] as String,
    name: value['name'] as String,
    hostname: value['hostname'] as String? ?? '',
    addresses: value['addresses'] as String? ?? '',
    platform: value['platform'] as String? ?? '',
    online: value['online'] as bool?,
    favorite: value['favorite'] == true,
    requiresVerification: value['requires_verification'] == true);

String contactTime(DateTime time) {
  final now = DateTime.now();
  if (time.year == now.year && time.month == now.month && time.day == now.day) {
    return '${time.hour.toString().padLeft(2, '0')}:${time.minute.toString().padLeft(2, '0')}';
  }
  return '${time.month}/${time.day}';
}

String contactSize(int size) {
  if (size >= 1024 * 1024 * 1024) {
    return '${(size / (1024 * 1024 * 1024)).toStringAsFixed(1)} GB';
  }
  if (size >= 1024 * 1024) {
    return '${(size / (1024 * 1024)).toStringAsFixed(1)} MB';
  }
  if (size >= 1024) return '${(size / 1024).toStringAsFixed(1)} KB';
  return '$size B';
}

enum ContactConnectionAction { tunnel, rdp, camera }

String contactConnectionLabel(ContactConnectionAction action) =>
    switch (action) {
      ContactConnectionAction.tunnel => 'TCP 隧道',
      ContactConnectionAction.rdp => 'Windows RDP',
      ContactConnectionAction.camera => '查看摄像头',
    };

class ContactConnectionPreferences {
  final bool rememberPassword, hasPassword;
  const ContactConnectionPreferences(
      {required this.rememberPassword, required this.hasPassword});
  factory ContactConnectionPreferences.fromJson(Map<String, dynamic> value) =>
      ContactConnectionPreferences(
          rememberPassword: value['remember_password'] == true,
          hasPassword: value['has_password'] == true);
}

/// Conversation rows always show the time, including records from earlier days.
String contactTimelineTime(DateTime time) =>
    '${time.hour.toString().padLeft(2, '0')}:${time.minute.toString().padLeft(2, '0')}:${time.second.toString().padLeft(2, '0')}';

List<ContactMessage> contactTimeline(List<ContactMessage> entries) =>
    [...entries]..sort((a, b) {
        final order = a.timestamp.compareTo(b.timestamp);
        return order != 0 ? order : a.id.compareTo(b.id);
      });
