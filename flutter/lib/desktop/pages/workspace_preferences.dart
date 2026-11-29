import 'package:flutter/material.dart';
import '../../common/desk_tokens.dart';
import '../../common/app_branding.dart';

/// Also themes preferences when embedded in a separate navigator.
class WorkspacePreferencesTheme extends StatelessWidget {
  final Widget child;
  const WorkspacePreferencesTheme({required this.child, super.key});

  @override
  Widget build(BuildContext context) =>
      Theme(data: DeskTokens.theme(Theme.of(context)), child: child);
}

class WorkspaceSettingsSection {
  final String id, label, description;
  final IconData icon;
  const WorkspaceSettingsSection(
      {required this.id,
      required this.label,
      required this.description,
      required this.icon});
}

class WorkspaceSettingsView extends StatelessWidget {
  final List<WorkspaceSettingsSection> sections;
  final int selected;
  final ValueChanged<int> onSelect;
  final VoidCallback onBack;
  final Widget child;
  const WorkspaceSettingsView(
      {required this.sections,
      required this.selected,
      required this.onSelect,
      required this.onBack,
      required this.child,
      super.key});

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context), section = sections[selected];
    return Material(
        color: p.background,
        child: LayoutBuilder(builder: (context, bounds) {
          final compact = bounds.maxWidth < 820;
          return Row(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
            Container(
                width: compact ? 70 : 218,
                color: DeskTokens.rail,
                child: Column(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                      Padding(
                          padding: EdgeInsets.fromLTRB(
                              compact ? 16 : 22, 23, 16, 24),
                          child: Row(children: [
                            Container(
                                width: 38,
                                height: 38,
                                alignment: Alignment.center,
                                decoration: BoxDecoration(
                                    color: DeskTokens.mint,
                                    borderRadius: BorderRadius.circular(13)),
                                child: const Text('N',
                                    style: TextStyle(
                                        fontSize: 26,
                                        fontWeight: FontWeight.w600,
                                        color: DeskTokens.rail))),
                            if (!compact) ...[
                              const SizedBox(width: 12),
                              const Expanded(
                                  child: FittedBox(fit: BoxFit.scaleDown, alignment: Alignment.centerLeft,
                                    child: Text(nearDeskDisplayName,
                                      maxLines: 1,
                                      overflow: TextOverflow.ellipsis,
                                      style: TextStyle(
                                          color: Colors.white,
                                          fontSize: 21,
                                          fontWeight: FontWeight.w600)))),
                            ],
                          ])),
                      Expanded(
                          child: ListView(
                              padding: EdgeInsets.symmetric(
                                  horizontal: compact ? 10 : 12),
                              children: [
                            for (var index = 0;
                                index < sections.length;
                                index++)
                              _navigation(sections[index], index, compact)
                          ])),
                      const SizedBox(height: 10),
                    ])),
            Expanded(
                child: Column(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                  Container(
                      height: 72,
                      padding: const EdgeInsets.symmetric(horizontal: 22),
                      decoration: BoxDecoration(
                          color: p.surface,
                          border: Border(bottom: BorderSide(color: p.border))),
                      child: Row(children: [
                        Text('应用设置',
                            style: TextStyle(
                                color: p.text,
                                fontSize: 23,
                                fontWeight: FontWeight.w600)),
                        const Spacer(),
                        TextButton.icon(
                            key: const ValueKey('preferences-back'),
                            onPressed: onBack,
                            icon: const Icon(Icons.arrow_back, size: 17),
                            label: const Text('返回联系人')),
                      ])),
                  Padding(
                      padding: const EdgeInsets.fromLTRB(26, 22, 26, 10),
                      child: DeskSectionHeading(section.icon, section.label,
                          subtitle: section.description)),
                  Expanded(child: child),
                ])),
          ]);
        }));
  }

  Widget _navigation(
      WorkspaceSettingsSection section, int index, bool compact) {
    final active = index == selected;
    return Padding(
        padding: const EdgeInsets.only(bottom: 8),
        child: Tooltip(
            message: section.label,
            child: Material(
                color: active ? const Color(0xFF304B44) : Colors.transparent,
                borderRadius: BorderRadius.circular(10),
                child: InkWell(
                    key: ValueKey('preferences-${section.id}'),
                    borderRadius: BorderRadius.circular(10),
                    onTap: () => onSelect(index),
                    child: SizedBox(
                        height: 46,
                        child: Row(
                            mainAxisAlignment: compact
                                ? MainAxisAlignment.center
                                : MainAxisAlignment.start,
                            children: [
                              if (!compact) const SizedBox(width: 14),
                              Icon(section.icon,
                                  size: 20,
                                  color: active
                                      ? DeskTokens.mint
                                      : DeskTokens.railMuted),
                              if (!compact) ...[
                                const SizedBox(width: 12),
                                Expanded(
                                    child: Text(section.label,
                                        maxLines: 1,
                                        overflow: TextOverflow.ellipsis,
                                        style: TextStyle(
                                            color: active
                                                ? DeskTokens.mint
                                                : DeskTokens.railMuted,
                                            fontSize: 13,
                                            fontWeight: active
                                                ? FontWeight.w600
                                                : FontWeight.w400))),
                                const SizedBox(width: 12),
                              ],
                            ]))))));
  }
}

class WorkspaceSettingsCard extends StatelessWidget {
  final String title;
  final List<Widget> children, actions;
  const WorkspaceSettingsCard(
      {required this.title,
      required this.children,
      this.actions = const [],
      super.key});

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    return Align(
        alignment: Alignment.topLeft,
        child: Container(
            constraints: const BoxConstraints(maxWidth: 840),
            margin: const EdgeInsets.fromLTRB(24, 12, 24, 4),
            padding: const EdgeInsets.fromLTRB(20, 18, 20, 16),
            decoration: BoxDecoration(
                color: p.surface,
                border: Border.all(color: p.border),
                borderRadius: BorderRadius.circular(12)),
            child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  Row(children: [
                    Expanded(
                        child: Text(title,
                            style: TextStyle(
                                color: p.text,
                                fontSize: 16,
                                fontWeight: FontWeight.w600))),
                    ...actions,
                  ]),
                  const SizedBox(height: 12),
                  ...children,
                ])));
  }
}
