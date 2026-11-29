String mcpDiagnosticText(Map<String, dynamic> result) {
  if (result['error'] != null) return '检查失败：${result['error']}';
  final check = result['self_check'];
  final missing = check is Map ? check['missing_tools'] : null;
  final missingText = missing is List && missing.isNotEmpty
      ? '\n缺少工具 ${missing.whereType<String>().join('、')}' : '';
  if (result['configuration'] == 'reload_required') {
    return '控制器配置已更改或无法读取，请重新加载 MCP 并重新核对目标。';
  }
  final preflight = result['preflight'];
  if (preflight is! Map) {
    final passed = check is Map && check['ok'] == true;
    return '本机配置：${result['configuration'] == 'valid' ? '有效' : '未验证'}\n'
        '本机 MCP 接口自检：${passed ? '通过' : '未通过'}$missingText\n'
        '当前 AI 会话：需在该会话调用 neardesk_mcp_status 确认；看不到工具时请重新加载 MCP 或新建会话。';
  }
  const pairings = {'verified': '身份已验证', 'identity_mismatch': '身份不一致，已停止连接'};
  final data = preflight['data'];
  final projects = data is Map ? data['projects'] : null;
  final names = projects is List
      ? projects
          .whereType<Map>()
          .map((p) => p['name'])
          .whereType<String>()
          .join('、')
      : '';
  const reasons = {
    'target_not_configured': '该联系人尚未配置到本机 MCP。',
    'agent_endpoint_unavailable': '已到达对端，但无法打开 Agent 端点。请检查对方用户客户端和 Agent 配置。',
    'tunnel_unavailable': 'NearDesk 通道尚未连通，不能据此判断远端任务已停止。',
    'desktop_login_refused': '远端登录未通过，请查看具体登录原因。',
    'permission_denied': '对端明确拒绝了该请求，请核对已有授权。',
    'api_incompatible': 'Agent 接口不兼容，请核对两端版本。',
    'identity_mismatch': '联系人身份与 MCP 配置不同，未发起连接。',
  };
  final diagnostic = preflight['diagnostic'];
  final reason = diagnostic is Map
      ? reasons[diagnostic['code']] ?? diagnostic['next_step']
      : null;
  return '联系人：${pairings[preflight['contact_pairing']] ?? '身份未验证'}\n'
      'MCP 目标：${preflight['configuration'] == 'configured' ? '已配置' : '未配置'}\n'
      'Agent 接口：${preflight['agent_api'] == 'reachable' ? '已连通' : '未验证'}\n'
      '授权项目：${projects is List ? (names.isEmpty ? '无' : names) : '未验证'}'
      '${reason == null ? '' : '\n$reason'}$missingText';
}
