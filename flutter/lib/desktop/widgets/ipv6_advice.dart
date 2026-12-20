import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../../common.dart'
    show isMacOS, isWindows, mainGetLocalBoolOptionSync, isOptionFixed;
import '../../common/desk_tokens.dart';
import '../../consts.dart';
import '../../models/connection_path.dart';
import '../../models/platform_model.dart';

// F12 and an affected session can request the same Windows check together.
Future<Map<String, dynamic>>? _pending;
final _age = Stopwatch();
Future<Map<String, dynamic>> localDiagnosis({bool refresh = true}) {
  // Don't start another OS check for every dip in quality. F12 can refresh it.
  if (_age.isRunning && (refresh || _age.elapsed.inSeconds >= 30)) {
    _pending = null;
    _age.stop();
  }
  return _pending ??= bind
      .mainGetCommon(key: 'connection-diagnosis')
      .then((raw) => jsonDecode(raw) as Map<String, dynamic>)
      .whenComplete(() => _age
        ..reset()
        ..start());
}

enum Ipv6Guide {
  adapter('电脑设置', '检查 IPv6 设置'),
  network('路由器', '查看路由器 IPv6 设置'),
  app('nearDesk', '尝试开启 IPv6');

  const Ipv6Guide(this.label, this.action);
  final String label, action;

  List<String> get steps {
    switch (this) {
      case app:
        return const [
          '打开「设置 → 常规」。',
          '展开「高级 / 专业模式」，打开「显示专业设置」。',
          '在「其他」勾选「启用 IPv6 P2P 连接」。',
        ];
      case adapter:
        if (isWindows) {
          return const [
            '按 Win + R，输入 ncpa.cpl，按回车。',
            '右键当前网络，选择「属性」。',
            '勾选「Internet 协议版本 6 (TCP/IPv6)」，点「确定」。',
          ];
        }
        if (isMacOS) {
          return const [
            '打开「系统设置 → 网络」，选择当前网络。',
            '点「详细信息 → TCP/IP」。',
            '将「配置 IPv6」设为「自动」，点「好」。',
          ];
        }
        return const [
          '在「设置」中打开「网络」或「Wi-Fi」。',
          '点当前网络旁的齿轮，选择「IPv6」。',
          '选择「自动」，点「应用」。',
        ];
      case network:
        return const [
          '用路由器 App 或机身上的管理地址登录。',
          '在「上网设置」或「高级设置」中开启 IPv6。',
          '保留 IPv4，点「保存」。若仍无 IPv6，请咨询宽带运营商。',
        ];
    }
  }

  static bool get _canChangeAppSetting =>
      bind.mainGetBuildinOption(key: kOptionHideGeneralSetting) != 'Y' &&
      !bind.isIncomingOnly() &&
      !isOptionFixed(kOptionEnableIpv6Punch);

  static Future<Ipv6Guide?> check() async {
    if (!mainGetLocalBoolOptionSync(kOptionEnableIpv6Punch)) {
      return _canChangeAppSetting ? app : null;
    }
    if (!isWindows) return null;
    return forNetwork(await localDiagnosis(refresh: false));
  }

  static Ipv6Guide? forNetwork(Map<String, dynamic> result) {
    final blockers = result['blockers'];
    if (result['has_public_ipv6'] != false ||
        blockers is! List ||
        blockers.contains('probe_unverified')) return null;
    if (blockers.contains('adapter_binding_disabled')) return adapter;
    if (blockers.contains('no_usable_address')) return network;
    return null;
  }
}

const _networkWarning = '修改网络可能断网，请先结束远控。';
const _verifyPath = '重连后，在「连接概览」查看是否显示「IPv6 直连」。';

// Copy exactly the available instructions, with the visible page first.
String _guideText(List<Ipv6Guide> topics, Ipv6Guide selected) {
  final os = isWindows ? 'Windows' : (isMacOS ? 'macOS' : 'Linux');
  final text = StringBuffer('如何开启 IPv6\n$_networkWarning\n');
  for (final topic in [selected, ...topics.where((t) => t != selected)]) {
    text.writeln();
    text.writeln(topic == Ipv6Guide.adapter ? '电脑设置（$os）' : topic.label);
    final steps = topic.steps;
    for (var i = 0; i < steps.length; i++) {
      text.writeln('${i + 1}. ${steps[i]}');
    }
  }
  return '$text\n$_verifyPath';
}

// The settings page can open the same instructions without a live session.
Future<void> showIpv6Guide(BuildContext context,
    {Ipv6Guide? suggestion, LatencyComparison? comparison}) {
  final topics = [
    Ipv6Guide.adapter,
    Ipv6Guide.network,
    if (Ipv6Guide._canChangeAppSetting) Ipv6Guide.app,
  ];
  var selected = topics.contains(suggestion) ? suggestion! : Ipv6Guide.adapter;
  bool? copied;
  return showDialog<void>(
    context: context,
    builder: (context) => StatefulBuilder(builder: (context, setState) {
      final p = DeskPalette.of(context);
      final steps = selected.steps;
      return AlertDialog(
        insetPadding: const EdgeInsets.symmetric(horizontal: 14, vertical: 12),
        titlePadding: const EdgeInsets.fromLTRB(20, 18, 20, 0),
        contentPadding: const EdgeInsets.fromLTRB(20, 12, 20, 4),
        title: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            const Text('如何开启 IPv6',
                style: TextStyle(fontSize: 18, fontWeight: FontWeight.w600)),
            const SizedBox(height: 12),
            Row(children: [
              for (final topic in topics)
                Expanded(
                    child: Semantics(
                  selected: selected == topic,
                  child: TextButton(
                    style: TextButton.styleFrom(
                      backgroundColor: selected == topic ? p.accentSoft : null,
                      foregroundColor: selected == topic ? p.accent : p.muted,
                      padding: const EdgeInsets.symmetric(vertical: 8),
                      tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                    ),
                    onPressed: () => setState(() {
                      selected = topic;
                      copied = null;
                    }),
                    child: Text(topic.label),
                  ),
                )),
            ]),
          ],
        ),
        content: SizedBox(
          width: 390,
          child: SingleChildScrollView(
            key: ValueKey(selected),
            child:
                Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
              if (comparison != null)
                Text(
                    '近期 IPv6 约 ${comparison.ipv6} ms，当前 IPv4 约 ${comparison.ipv4} ms。'),
              if (selected != Ipv6Guide.app)
                Padding(
                  padding: EdgeInsets.only(top: comparison == null ? 0 : 8),
                  child:
                      Text(_networkWarning, style: TextStyle(color: p.amber)),
                ),
              for (var i = 0; i < steps.length; i++)
                Padding(
                  padding: const EdgeInsets.only(top: 10),
                  child: Row(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Text('${i + 1}.  ',
                            style: TextStyle(
                                color: p.success, fontWeight: FontWeight.bold)),
                        Expanded(child: Text(steps[i])),
                      ]),
                ),
              const Divider(height: 20),
              Text(_verifyPath, style: TextStyle(color: p.muted)),
            ]),
          ),
        ),
        actions: [
          FilledButton.icon(
            onPressed: () async {
              final page = selected;
              bool success;
              try {
                await Clipboard.setData(
                    ClipboardData(text: _guideText(topics, page)));
                success = true;
              } catch (_) {
                success = false;
              }
              if (context.mounted && page == selected) {
                setState(() => copied = success);
              }
            },
            icon: Icon(copied == true ? Icons.check : Icons.copy_outlined,
                size: 16),
            label: Text(switch (copied) {
              true => '已复制',
              false => '复制失败，重试',
              null => '复制内容',
            }),
          ),
          TextButton(
              onPressed: () => Navigator.pop(context), child: const Text('知道了'))
        ],
      );
    }),
  );
}

class Ipv6Advice extends StatefulWidget {
  const Ipv6Advice(
      {super.key, this.overlay = false, this.visible = true, this.comparison});
  final bool overlay;
  final bool visible;
  final LatencyComparison? comparison;

  @override
  State<Ipv6Advice> createState() => _Ipv6AdviceState();
}

class _Ipv6AdviceState extends State<Ipv6Advice> {
  Future<Ipv6Guide?>? _guide;
  bool _dismissed = false;

  @override
  void didUpdateWidget(Ipv6Advice oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (!widget.visible) _guide = null;
  }

  @override
  Widget build(BuildContext context) {
    if (_dismissed || !widget.visible) return const SizedBox.shrink();
    return FutureBuilder<Ipv6Guide?>(
      future: _guide ??= Ipv6Guide.check(),
      builder: (context, snapshot) {
        final guide = snapshot.data;
        if (guide == null) return const SizedBox.shrink();
        final color =
            widget.overlay ? DeskTokens.cyan : DeskPalette.of(context).success;
        return Padding(
          padding: EdgeInsets.only(bottom: widget.overlay ? 4 : 0),
          child: Material(
            color:
                widget.overlay ? const Color(0xF0141418) : Colors.transparent,
            borderRadius: BorderRadius.circular(18),
            child: Row(mainAxisSize: MainAxisSize.min, children: [
              Flexible(
                  child: TextButton(
                style: TextButton.styleFrom(
                    foregroundColor: color,
                    minimumSize: const Size(0, 30),
                    padding:
                        EdgeInsets.fromLTRB(widget.overlay ? 12 : 0, 4, 4, 4),
                    tapTargetSize: MaterialTapTargetSize.shrinkWrap),
                onPressed: () => showIpv6Guide(context,
                    suggestion: guide, comparison: widget.comparison),
                child: Text(
                    widget.comparison == null
                        ? guide.action
                        : '近期 IPv6 延迟更低 · ${guide.action}',
                    style: const TextStyle(
                        fontSize: 12, fontWeight: FontWeight.w600)),
              )),
              IconButton(
                tooltip: '关闭建议',
                constraints:
                    const BoxConstraints.tightFor(width: 30, height: 30),
                padding: EdgeInsets.zero,
                iconSize: 14,
                icon: Icon(Icons.close, color: color),
                onPressed: () => setState(() => _dismissed = true),
              ),
            ]),
          ),
        );
      },
    );
  }
}
