import 'package:flutter/material.dart';

import '../../common/desk_tokens.dart';

/// Visual weight of a [SplitButton]. [filled] mirrors a primary action,
/// [outlined] a secondary one, and [plain] a bare toolbar icon.
enum SplitButtonVariant { filled, outlined, plain }

/// One selectable row behind a [SplitButton]'s arrow.
class SplitButtonAction<T> {
  final T value;
  final IconData icon;
  final String label;
  const SplitButtonAction({
    required this.value,
    required this.icon,
    required this.label,
  });
}

/// QQ-style split button: the main action on the left and a small arrow on the
/// right that opens a menu of related actions.
///
/// Both halves are painted as one control — rounded outside corners, a square
/// seam and a hairline divider — so they read as a single button while keeping
/// two independent click targets. The arrow stays narrow because it only
/// reveals alternatives; the main action remains the large, obvious target.
/// Set [label] to null for an icon-only control such as the composer toolbar,
/// where the arrow sits directly next to the icon like QQ's folder button.
class SplitButton<T> extends StatelessWidget {
  final IconData? icon;
  final String? label;
  final VoidCallback? onPressed;
  final List<SplitButtonAction<T>> actions;
  final ValueChanged<T> onSelected;
  final SplitButtonVariant variant;
  final String menuTooltip;
  final String? tooltip;

  /// Keeps the arrow usable while the main action is disabled. Defaults to the
  /// main action's state; the composer send button uses this so files can be
  /// sent before any text has been typed.
  final bool? menuEnabled;

  const SplitButton({
    this.icon,
    required this.onPressed,
    required this.actions,
    required this.onSelected,
    this.label,
    this.variant = SplitButtonVariant.outlined,
    this.menuTooltip = '更多操作',
    this.tooltip,
    this.menuEnabled,
    super.key,
  });

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    final enabled = onPressed != null;
    final menuOn = menuEnabled ?? enabled;
    final (background, foreground, border) = switch ((variant, enabled)) {
      (SplitButtonVariant.filled, true) => (p.accent, p.onAccent, null),
      (SplitButtonVariant.filled, false) => (p.inset, p.muted, null),
      (SplitButtonVariant.outlined, true) =>
        (Colors.transparent, p.accent, p.outline),
      (SplitButtonVariant.outlined, false) =>
        (Colors.transparent, p.muted, p.border),
      (SplitButtonVariant.plain, true) =>
        (Colors.transparent, p.text, null),
      (SplitButtonVariant.plain, false) =>
        (Colors.transparent, p.border, null),
    };
    final height = label == null ? 36.0 : 40.0;
    final mainBody = InkWell(
      onTap: onPressed,
      hoverColor: variant == SplitButtonVariant.filled && enabled
          ? foreground.withOpacity(.08)
          : null,
      child: Padding(
        padding: EdgeInsets.symmetric(horizontal: label == null ? 10 : 14),
        child: Row(mainAxisSize: MainAxisSize.min, children: [
          if (icon != null)
            Icon(icon, size: label == null ? 19 : 17, color: foreground),
          if (icon != null && label != null) const SizedBox(width: 7),
          if (label != null)
            Text(label!,
                style: Theme.of(context)
                    .textTheme
                    .labelLarge
                    ?.copyWith(color: foreground)),
        ]),
      ),
    );
    final main = tooltip == null
        ? mainBody
        : Tooltip(message: tooltip!, child: mainBody);
    final menu = actions.isEmpty
        ? null
        : PopupMenuButton<T>(
            tooltip: menuTooltip,
            enabled: menuOn,
            onSelected: onSelected,
            itemBuilder: (context) => [
              for (final action in actions)
                PopupMenuItem<T>(
                  value: action.value,
                  child: Row(children: [
                    Icon(action.icon, size: 17, color: p.muted),
                    const SizedBox(width: 10),
                    Text(action.label,
                        style: TextStyle(color: p.text, fontSize: 13)),
                  ]),
                ),
            ],
            child: SizedBox(
              width: 32,
              height: height,
              child: Icon(Icons.expand_more, size: 17, color: foreground),
            ),
          );
    return Material(
      color: background,
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(8),
        side: border == null ? BorderSide.none : BorderSide(color: border),
      ),
      clipBehavior: Clip.antiAlias,
      child: SizedBox(
        height: height,
        child: Row(mainAxisSize: MainAxisSize.min, children: [
          main,
          if (menu != null) ...[
            if (variant != SplitButtonVariant.plain)
              Container(
                width: 1,
                height: 18,
                color: variant == SplitButtonVariant.filled && enabled
                    ? foreground.withOpacity(.28)
                    : border ?? p.border,
              ),
            menu,
          ],
        ]),
      ),
    );
  }
}
