import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import '../../common/desk_tokens.dart';
import '../../models/model.dart';
import 'ipv6_advice.dart';

class DiagnosticsShortcut {
  bool _captured = false;

  KeyEventResult handle(KeyEvent event, VoidCallback toggle) {
    if (event.logicalKey != LogicalKeyboardKey.f12) {
      return KeyEventResult.ignored;
    }
    if (event is KeyDownEvent) {
      _captured = const SingleActivator(LogicalKeyboardKey.f12)
          .accepts(event, HardwareKeyboard.instance);
      if (_captured) toggle();
    }
    final result = _captured ? KeyEventResult.handled : KeyEventResult.ignored;
    if (event is KeyUpEvent) _captured = false;
    return result;
  }
}

Future<String> _diagnose() async {
  final result = await localDiagnosis();
  const labels = {
    'no_usable_address': '当前没有可用的公网 IPv6 地址',
    'adapter_binding_disabled': '部分网卡未启用 IPv6',
    'firewall_blocked': '入站连接受限',
    'upnp_disabled': '自动端口映射不可用',
    'probe_unverified': '部分网络条件尚未测得',
    'peer_path_failed': '通往对方的路径未建立',
  };
  final blockers =
      (result['blockers'] as List).map((b) => labels[b] ?? '有未识别的网络限制');
  return blockers.isEmpty ? '本机检查未发现连接障碍' : blockers.join('，');
}

class SessionDiagnostics extends StatefulWidget {
  final QualityMonitorModel model;
  final Future<String> Function() diagnose;
  const SessionDiagnostics(
      {super.key, required this.model, this.diagnose = _diagnose});
  @override
  State<SessionDiagnostics> createState() => _SessionDiagnosticsState();
}

class _SessionDiagnosticsState extends State<SessionDiagnostics> {
  late final Future<String> _diagnosis = widget.diagnose();

  Widget _metric(String label, String value, {Color? valueColor}) => Padding(
        padding: const EdgeInsets.symmetric(vertical: 2.5),
        child: Row(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            SizedBox(
              width: 84,
              child: Text(
                label,
                style: const TextStyle(
                  color: Color(0xFF8E8E9A),
                  fontSize: 12,
                ),
              ),
            ),
            Expanded(
              child: Text(
                value,
                textAlign: TextAlign.right,
                style: DeskTokens.mono.copyWith(
                  color: valueColor ?? Colors.white,
                  fontSize: 12,
                  fontWeight: FontWeight.w600,
                ),
              ),
            ),
          ],
        ),
      );

  @override
  Widget build(BuildContext context) => AbsorbPointer(
        child: Container(
          width: 288,
          decoration: BoxDecoration(
            color: const Color(0xED141418),
            borderRadius: BorderRadius.circular(12),
            border: Border.all(color: const Color(0xFF2C2C34)),
            boxShadow: const [
              BoxShadow(
                color: Color(0x55000000),
                blurRadius: 18,
                offset: Offset(0, 6),
              ),
            ],
          ),
          child: Material(
            color: Colors.transparent,
            child: Padding(
              padding: const EdgeInsets.fromLTRB(14, 12, 14, 12),
              child: DefaultTextStyle.merge(
                style: const TextStyle(
                  fontFamily: DeskTokens.fontFamily,
                  fontFamilyFallback: DeskTokens.fontFamilyFallback,
                  fontSize: 12.5,
                  color: Colors.white,
                ),
                child: AnimatedBuilder(
                  animation: widget.model,
                  builder: (context, _) {
                    final data = widget.model.data;
                    final delay = int.tryParse(data.delay ?? '');
                    final loss = double.tryParse(data.receiveLoss ?? '');
                    final delayColor = delay == null
                        ? const Color(0xFF8E8E9A)
                        : delay <= 50
                            ? const Color(0xFF34D399)
                            : delay <= 150
                                ? const Color(0xFFF5B969)
                                : const Color(0xFFF87171);
                    final lossColor = loss == null
                        ? const Color(0xFF8E8E9A)
                        : loss < 1
                            ? const Color(0xFF34D399)
                            : loss < 5
                                ? const Color(0xFFF5B969)
                                : const Color(0xFFF87171);
                    final path = data.path?.label ?? widget.model.transport;
                    return Column(
                      mainAxisSize: MainAxisSize.min,
                      crossAxisAlignment: CrossAxisAlignment.stretch,
                      children: [
                        Row(children: [
                          Container(
                            width: 7,
                            height: 7,
                            decoration: const BoxDecoration(
                              color: Color(0xFF22C55E),
                              shape: BoxShape.circle,
                            ),
                          ),
                          const SizedBox(width: 8),
                          const Expanded(
                            child: Text(
                              '会话诊断 · F12 关闭',
                              style: TextStyle(
                                fontSize: 12.5,
                                fontWeight: FontWeight.w600,
                                color: Colors.white,
                              ),
                            ),
                          ),
                        ]),
                        const Padding(
                          padding: EdgeInsets.symmetric(vertical: 8),
                          child: Divider(
                              height: 1, color: Color(0xFF25252C)),
                        ),
                        _metric('实际帧率', '${data.fps ?? "待测"} FPS'),
                        _metric('接收速率', data.speed ?? '待测'),
                        _metric('目标码率', '${data.targetBitrate ?? "待测"} kb/s'),
                        _metric(
                          '往返延迟',
                          delay == null ? '待测' : '$delay ms',
                          valueColor: delayColor,
                        ),
                        _metric(
                          '接收丢包估计',
                          loss == null ? '暂无测量' : '$loss%',
                          valueColor: lossColor,
                        ),
                        _metric(
                          '图像编码',
                          '${data.codecFormat ?? "待测"} ${data.chroma ?? ""}'.trim(),
                        ),
                        _metric('连接路径', path ?? '待测'),
                        if (data.ipv4.comparison case final comparison?)
                          _metric('近期 IPv6', '${comparison.ipv6} ms'),
                        const Padding(
                          padding: EdgeInsets.symmetric(vertical: 8),
                          child: Divider(
                              height: 1, color: Color(0xFF25252C)),
                        ),
                        FutureBuilder<String>(
                          future: _diagnosis,
                          builder: (context, state) => Text(
                            '本机诊断　${state.hasError ? "未能完成检查" : state.data ?? "正在检查…"}',
                            style: const TextStyle(
                              color: Color(0xFFD4D4DC),
                              fontSize: 11.5,
                              height: 1.45,
                            ),
                          ),
                        ),
                      ],
                    );
                  },
                ),
              ),
            ),
          ),
        ),
      );
}

class SessionStatusLine extends StatelessWidget {
  final QualityMonitorModel model;
  const SessionStatusLine({super.key, required this.model});
  @override
  Widget build(BuildContext context) => AnimatedBuilder(
        animation: model,
        builder: (context, _) {
          final data = model.data;
          final path = data.path;
          if (path == null) return const SizedBox.shrink();
          return Column(
            crossAxisAlignment: CrossAxisAlignment.end,
            mainAxisSize: MainAxisSize.min,
            children: [
              if (path.family == 'IPv4')
                Ipv6Advice(
                    overlay: true,
                    visible: data.ipv4.suggestIpv6,
                    comparison: data.ipv4.comparison),
              IgnorePointer(
                  child: DecoratedBox(
                decoration: BoxDecoration(
                  color: const Color(0xE6141418),
                  borderRadius: BorderRadius.circular(999),
                  border: Border.all(color: const Color(0xFF2E2E36)),
                ),
                child: Padding(
                  padding:
                      const EdgeInsets.symmetric(vertical: 4, horizontal: 10),
                  child: Row(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      Container(
                        width: 6,
                        height: 6,
                        decoration: const BoxDecoration(
                          shape: BoxShape.circle,
                          color: Color(0xFF22C55E),
                        ),
                      ),
                      const SizedBox(width: 6),
                      Flexible(
                          child: Text(
                        [
                          path.label,
                          if (data.delay != null) '${data.delay} ms',
                          if (data.codecFormat != null) data.codecFormat!,
                          if (data.chroma != null) data.chroma!,
                        ].join(' · '),
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: DeskTokens.mono.copyWith(
                          fontSize: 11,
                          color: Colors.white,
                          fontWeight: FontWeight.w500,
                        ),
                      )),
                    ],
                  ),
                ),
              )),
            ],
          );
        },
      );
}
