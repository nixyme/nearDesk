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
  const WorkspaceSettingsSection({
    required this.id,
    required this.label,
    required this.description,
    required this.icon,
  });
}

class WorkspaceSettingsView extends StatelessWidget {
  final List<WorkspaceSettingsSection> sections;
  final int selected;
  final ValueChanged<int> onSelect;
  final VoidCallback onBack;
  final Widget child;
  const WorkspaceSettingsView({
    required this.sections,
    required this.selected,
    required this.onSelect,
    required this.onBack,
    required this.child,
    super.key,
  });

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context), section = sections[selected];
    return Material(
      color: p.background,
      child: LayoutBuilder(builder: (context, bounds) {
        final compact = bounds.maxWidth < 820;
        return Row(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
          Container(
            width: compact ? 64 : 216,
            decoration: BoxDecoration(
              color: p.railBg,
              border: Border(right: BorderSide(color: p.railDivider)),
            ),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                SizedBox(
                  height: 56,
                  child: Padding(
                    padding: EdgeInsets.symmetric(horizontal: compact ? 16 : 18),
                    child: Row(
                      mainAxisAlignment: compact
                          ? MainAxisAlignment.center
                          : MainAxisAlignment.start,
                      children: [
                        const NearDeskBrandMark(size: 20),
                        if (!compact) ...[
                          const SizedBox(width: 10),
                          Expanded(
                            child: FittedBox(
                              fit: BoxFit.scaleDown,
                              alignment: Alignment.centerLeft,
                              child: Text(
                                nearDeskDisplayName,
                                maxLines: 1,
                                overflow: TextOverflow.ellipsis,
                                style: TextStyle(
                                  color: p.text,
                                  fontSize: 15.5,
                                  fontWeight: FontWeight.w600,
                                  letterSpacing: -.2,
                                ),
                              ),
                            ),
                          ),
                        ],
                      ],
                    ),
                  ),
                ),
                const SizedBox(height: 6),
                Expanded(
                  child: ListView(
                    padding: EdgeInsets.symmetric(
                        horizontal: compact ? 10 : 10),
                    children: [
                      for (var index = 0; index < sections.length; index++)
                        _navigation(context, sections[index], index, compact)
                    ],
                  ),
                ),
                const SizedBox(height: 12),
              ],
            ),
          ),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Container(
                  height: 56,
                  padding: const EdgeInsets.symmetric(horizontal: 24),
                  decoration: BoxDecoration(
                    color: p.background,
                    border: Border(bottom: BorderSide(color: p.border)),
                  ),
                  child: Row(children: [
                    Text(
                      '应用设置',
                      style: TextStyle(
                        color: p.text,
                        fontSize: 15,
                        fontWeight: FontWeight.w600,
                        letterSpacing: -.15,
                      ),
                    ),
                    const Spacer(),
                    OutlinedButton.icon(
                      key: const ValueKey('preferences-back'),
                      onPressed: onBack,
                      style: OutlinedButton.styleFrom(
                        padding: const EdgeInsets.symmetric(
                            horizontal: 12, vertical: 7),
                        minimumSize: const Size(0, 32),
                      ),
                      icon: const Icon(Icons.arrow_back_rounded, size: 15),
                      label: const Text('返回联系人'),
                    ),
                  ]),
                ),
                Padding(
                  padding: const EdgeInsets.fromLTRB(24, 18, 24, 6),
                  child: DeskSectionHeading(section.icon, section.label,
                      subtitle: section.description),
                ),
                Expanded(child: child),
              ],
            ),
          ),
        ]);
      }),
    );
  }

  Widget _navigation(
    BuildContext context,
    WorkspaceSettingsSection section,
    int index,
    bool compact,
  ) {
    final p = DeskPalette.of(context);
    final active = index == selected;
    return Padding(
      padding: const EdgeInsets.only(bottom: 3),
      child: Tooltip(
        message: section.label,
        child: AnimatedContainer(
          duration: DeskTokens.fast,
          decoration: BoxDecoration(
            color: active ? p.railActive : Colors.transparent,
            borderRadius: BorderRadius.circular(8),
          ),
          child: Material(
            color: Colors.transparent,
            borderRadius: BorderRadius.circular(8),
            clipBehavior: Clip.antiAlias,
            child: InkWell(
              key: ValueKey('preferences-${section.id}'),
              borderRadius: BorderRadius.circular(8),
              hoverColor: p.railHover,
              onTap: () => onSelect(index),
              child: SizedBox(
                height: 36,
                child: Row(
                  mainAxisAlignment: compact
                      ? MainAxisAlignment.center
                      : MainAxisAlignment.start,
                  children: [
                    if (!compact) const SizedBox(width: 11),
                    Icon(
                      section.icon,
                      size: 17.5,
                      color: active ? p.railIconActive : p.railMuted,
                    ),
                    if (!compact) ...[
                      const SizedBox(width: 10),
                      Expanded(
                        child: Text(
                          section.label,
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: TextStyle(
                            color: active ? p.railIconActive : p.railMuted,
                            fontSize: 13,
                            fontWeight:
                                active ? FontWeight.w600 : FontWeight.w400,
                          ),
                        ),
                      ),
                      const SizedBox(width: 8),
                    ],
                  ],
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class WorkspaceSettingsCard extends StatelessWidget {
  final String title;
  final List<Widget> children, actions;
  const WorkspaceSettingsCard({
    required this.title,
    required this.children,
    this.actions = const [],
    super.key,
  });

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    return Align(
      alignment: Alignment.topLeft,
      child: Container(
        constraints: const BoxConstraints(maxWidth: 840),
        margin: const EdgeInsets.fromLTRB(24, 10, 24, 4),
        padding: const EdgeInsets.fromLTRB(20, 16, 20, 14),
        decoration: BoxDecoration(
          color: p.surface,
          border: Border.all(color: p.border),
          borderRadius: BorderRadius.circular(12),
          boxShadow: p.cardShadow,
        ),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Row(children: [
              Expanded(
                child: Text(
                  title,
                  style: TextStyle(
                    color: p.text,
                    fontSize: 14,
                    fontWeight: FontWeight.w600,
                  ),
                ),
              ),
              ...actions,
            ]),
            Padding(
              padding: const EdgeInsets.only(top: 10, bottom: 8),
              child: Divider(height: 1, color: p.border),
            ),
            ...children,
          ],
        ),
      ),
    );
  }
}
