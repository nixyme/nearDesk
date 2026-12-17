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

/// Split action button: main action on the left and a compact dropdown arrow
/// on the right that reveals closely related operations.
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
      (SplitButtonVariant.filled, true) => (p.ctaBg, p.ctaFg, null),
      (SplitButtonVariant.filled, false) => (p.inset, p.muted, p.border),
      (SplitButtonVariant.outlined, true) => (p.surface, p.text, p.outline),
      (SplitButtonVariant.outlined, false) =>
        (Colors.transparent, p.muted, p.border),
      (SplitButtonVariant.plain, true) =>
        (Colors.transparent, p.text, null),
      (SplitButtonVariant.plain, false) =>
        (Colors.transparent, p.muted.withOpacity(.45), null),
    };
    final isPlainIcon = variant == SplitButtonVariant.plain && label == null;
    final height = label == null ? 32.0 : 34.0;
    final arrowForeground =
        variant == SplitButtonVariant.filled && !enabled && menuOn
            ? p.text.withOpacity(.75)
            : foreground;
    final mainBody = InkWell(
      onTap: onPressed,
      hoverColor: variant == SplitButtonVariant.filled && enabled
          ? foreground.withOpacity(.10)
          : p.hover,
      child: Padding(
        padding: isPlainIcon
            ? EdgeInsets.only(left: 7, right: actions.isNotEmpty ? 3 : 7)
            : EdgeInsets.symmetric(horizontal: label == null ? 10 : 13),
        child: Row(mainAxisSize: MainAxisSize.min, children: [
          if (icon != null)
            Icon(icon, size: label == null ? 17.5 : 16, color: foreground),
          if (icon != null && label != null) const SizedBox(width: 6),
          if (label != null)
            Text(
              label!,
              style: Theme.of(context).textTheme.labelLarge?.copyWith(
                    color: foreground,
                    fontSize: 12.5,
                    fontWeight: FontWeight.w600,
                  ),
            ),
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
            offset: const Offset(0, 36),
            itemBuilder: (context) => [
              for (final action in actions)
                PopupMenuItem<T>(
                  value: action.value,
                  height: 36,
                  child: Row(children: [
                    Icon(action.icon, size: 16, color: p.muted),
                    const SizedBox(width: 10),
                    Text(action.label,
                        style: TextStyle(color: p.text, fontSize: 13)),
                  ]),
                ),
            ],
            child: SizedBox(
              width: isPlainIcon ? 18 : 26,
              height: height,
              child: Icon(
                Icons.expand_more,
                size: isPlainIcon ? 14.5 : 16,
                color: isPlainIcon ? p.muted : arrowForeground,
              ),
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
                height: 16,
                color: variant == SplitButtonVariant.filled && enabled
                    ? foreground.withOpacity(.20)
                    : border ?? p.border,
              ),
            menu,
          ],
        ]),
      ),
    );
  }
}
