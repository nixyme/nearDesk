import 'package:flutter/material.dart';

/// Presentation shared by the desktop windows and their navigator overlays.
class DeskTokens {
  DeskTokens._();

  static const rail = Color(0xFF173632);
  static const railMuted = Color(0xFFB3C9C1);
  static const mint = Color(0xFFA6E7C4);
  static const accent = Color(0xFF176348);
  static const mono = TextStyle(fontFamily: 'Consolas', fontSize: 12);

  static ThemeData theme(ThemeData base, [DeskPalette? palette]) {
    if (palette == null && base.extension<DeskPalette>() != null) return base;
    final p = palette ?? DeskPalette(base.brightness == Brightness.dark);
    final colors = base.colorScheme.copyWith(
      primary: p.accent,
      onPrimary: p.onAccent,
      secondary: p.accent,
      onSecondary: p.onAccent,
      primaryContainer: p.accentSoft,
      onPrimaryContainer: p.text,
      secondaryContainer: p.accentSoft,
      onSecondaryContainer: p.text,
      background: p.background,
      onBackground: p.text,
      surface: p.surface,
      onSurface: p.text,
      surfaceContainerHighest: p.inset,
      onSurfaceVariant: p.muted,
      outline: p.outline,
      outlineVariant: p.border,
      error: p.danger,
    );
    final text = base.textTheme.apply(
      fontFamily: 'Barlow',
      fontFamilyFallback: const [
        'Microsoft YaHei',
        'PingFang SC',
        'Noto Sans CJK SC'
      ],
      bodyColor: p.text,
      displayColor: p.text,
    );
    final control =
        RoundedRectangleBorder(borderRadius: BorderRadius.circular(8));
    OutlineInputBorder field(Color color, [double width = 1]) =>
        OutlineInputBorder(
          borderRadius: BorderRadius.circular(8),
          borderSide: BorderSide(color: color, width: width),
        );
    final popup = RoundedRectangleBorder(
      borderRadius: BorderRadius.circular(12),
      side: BorderSide(color: p.border),
    );
    return base.copyWith(
      extensions: [
        ...base.extensions.values
            .where((extension) => extension is! DeskPalette),
        p,
      ],
      colorScheme: colors,
      primaryColor: p.accent,
      scaffoldBackgroundColor: p.background,
      canvasColor: p.surface,
      cardColor: p.inset,
      dialogBackgroundColor: p.surface,
      dividerColor: p.border,
      hintColor: p.muted,
      hoverColor: p.hover,
      focusColor: p.accent.withOpacity(.16),
      textTheme: text.copyWith(
        titleLarge: text.titleLarge
            ?.copyWith(fontSize: 21, fontWeight: FontWeight.w600),
        titleMedium: text.titleMedium
            ?.copyWith(fontWeight: FontWeight.w600, letterSpacing: 0),
        labelLarge: text.labelLarge
            ?.copyWith(fontSize: 14, fontWeight: FontWeight.w600),
      ),
      iconTheme: base.iconTheme.copyWith(color: p.muted, size: 19),
      appBarTheme: base.appBarTheme.copyWith(
          backgroundColor: p.surface, foregroundColor: p.text, elevation: 0),
      dividerTheme: DividerThemeData(color: p.border, thickness: 1),
      cardTheme: CardTheme(
          color: p.surface,
          elevation: 0,
          surfaceTintColor: Colors.transparent,
          shape: popup),
      dialogTheme: DialogTheme(
        backgroundColor: p.surface,
        surfaceTintColor: Colors.transparent,
        elevation: 10,
        shape: RoundedRectangleBorder(
            borderRadius: BorderRadius.circular(16),
            side: BorderSide(color: p.border)),
        titleTextStyle: text.titleLarge?.copyWith(
            color: p.text, fontSize: 20, fontWeight: FontWeight.w600),
        contentTextStyle: text.bodyMedium?.copyWith(height: 1.45),
      ),
      inputDecorationTheme: InputDecorationTheme(
        isDense: true,
        filled: true,
        fillColor: p.field,
        contentPadding:
            const EdgeInsets.symmetric(horizontal: 12, vertical: 11),
        hintStyle: text.bodyMedium?.copyWith(color: p.muted),
        labelStyle: text.bodyMedium?.copyWith(color: p.muted),
        border: field(p.outline),
        enabledBorder: field(p.outline),
        disabledBorder: field(p.border),
        focusedBorder: field(p.accent, 2),
        errorBorder: field(p.danger),
        focusedErrorBorder: field(p.danger, 2),
      ),
      elevatedButtonTheme: ElevatedButtonThemeData(
          style: ElevatedButton.styleFrom(
        backgroundColor: p.accent,
        foregroundColor: p.onAccent,
        elevation: 0,
        shape: control,
        padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 10),
      )),
      filledButtonTheme: FilledButtonThemeData(
          style: FilledButton.styleFrom(
        shape: control,
        padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 10),
      )),
      outlinedButtonTheme: OutlinedButtonThemeData(
          style: OutlinedButton.styleFrom(
        foregroundColor: p.accent,
        side: BorderSide(color: p.outline),
        shape: control,
        padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
      )),
      textButtonTheme: TextButtonThemeData(
          style:
              TextButton.styleFrom(foregroundColor: p.accent, shape: control)),
      listTileTheme: base.listTileTheme.copyWith(
          iconColor: p.muted,
          textColor: p.text,
          selectedColor: p.accent,
          selectedTileColor: p.accentSoft),
      popupMenuTheme: base.popupMenuTheme.copyWith(
          color: p.surface, surfaceTintColor: Colors.transparent, shape: popup),
      menuTheme: MenuThemeData(
          style: MenuStyle(
              backgroundColor: WidgetStatePropertyAll(p.surface),
              shape: WidgetStatePropertyAll(popup))),
      menuBarTheme: MenuBarThemeData(
          style: MenuStyle(backgroundColor: WidgetStatePropertyAll(p.surface))),
      radioTheme: RadioThemeData(
          fillColor: WidgetStateProperty.resolveWith(
              (s) => s.contains(WidgetState.disabled)
                  ? null
                  : s.contains(WidgetState.selected)
                      ? p.accent
                      : p.muted)),
      checkboxTheme: CheckboxThemeData(
        shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(4)),
        fillColor: WidgetStateProperty.resolveWith(
            (s) => s.contains(WidgetState.disabled)
                ? null
                : s.contains(WidgetState.selected)
                    ? p.accent
                    : Colors.transparent),
        checkColor: WidgetStatePropertyAll(p.onAccent),
      ),
      switchTheme: SwitchThemeData(
        thumbColor: WidgetStateProperty.resolveWith(
            (s) => s.contains(WidgetState.disabled)
                ? null
                : s.contains(WidgetState.selected)
                    ? p.accent
                    : p.muted),
        trackColor: WidgetStateProperty.resolveWith(
            (s) => s.contains(WidgetState.disabled)
                ? null
                : s.contains(WidgetState.selected)
                    ? p.accent.withOpacity(.30)
                    : p.border),
      ),
      sliderTheme: base.sliderTheme.copyWith(
          activeTrackColor: p.accent,
          thumbColor: p.accent,
          inactiveTrackColor: p.border,
          overlayColor: p.accent.withOpacity(.12)),
      progressIndicatorTheme: ProgressIndicatorThemeData(
          color: p.accent, linearTrackColor: p.inset),
      tabBarTheme: base.tabBarTheme.copyWith(
          labelColor: p.text,
          unselectedLabelColor: p.muted,
          indicatorColor: p.accent),
      tooltipTheme: base.tooltipTheme.copyWith(
        waitDuration: const Duration(milliseconds: 400),
        decoration: BoxDecoration(
            color: p.text, borderRadius: BorderRadius.circular(7)),
        textStyle: text.bodySmall
            ?.copyWith(color: p.surface, fontSize: 12, height: 1.4),
        padding: const EdgeInsets.symmetric(horizontal: 11, vertical: 7),
      ),
    );
  }
}

@immutable
class DeskPalette extends ThemeExtension<DeskPalette> {
  final bool dark;
  const DeskPalette(this.dark);
  factory DeskPalette.of(BuildContext context) {
    final theme = Theme.of(context);
    return theme.extension<DeskPalette>() ??
        DeskPalette(theme.brightness == Brightness.dark);
  }

  Color get background =>
      dark ? const Color(0xFF131E1B) : const Color(0xFFF3F5F0);
  Color get surface => dark ? const Color(0xFF1B2924) : const Color(0xFFFFFEFA);
  Color get inset => dark ? const Color(0xFF283830) : const Color(0xFFEAF0E8);
  Color get field => dark ? const Color(0xFF17241F) : Colors.white;
  Color get border => dark ? const Color(0xFF36493E) : const Color(0xFFD7E1D7);
  Color get outline => dark ? const Color(0xFF657C6D) : const Color(0xFFA8B9AC);
  Color get text => dark ? const Color(0xFFEDF4ED) : const Color(0xFF1B3328);
  Color get muted => dark ? const Color(0xFFB3C4B8) : const Color(0xFF516A5C);
  Color get accent => dark ? DeskTokens.mint : DeskTokens.accent;
  Color get onAccent => dark ? const Color(0xFF103624) : Colors.white;
  Color get accentSoft =>
      dark ? const Color(0xFF2B4638) : const Color(0xFFE2F1E5);
  Color get hover => dark ? const Color(0xFF304138) : const Color(0xFFE5EDE4);
  Color get amber => dark ? const Color(0xFFEBBF83) : const Color(0xFF865619);
  Color get warningSurface =>
      dark ? const Color(0xFF3A3022) : const Color(0xFFFAF0D9);
  Color get danger => dark ? const Color(0xFFF1A89A) : const Color(0xFFA03F32);

  @override
  DeskPalette copyWith({bool? dark}) => DeskPalette(dark ?? this.dark);
  @override
  DeskPalette lerp(DeskPalette? other, double t) =>
      t < .5 ? this : other ?? this;
}

class DeskIconTile extends StatelessWidget {
  final IconData icon;
  final double size;
  const DeskIconTile(this.icon, {this.size = 36, super.key});

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    return Container(
        width: size,
        height: size,
        alignment: Alignment.center,
        decoration: BoxDecoration(
            color: p.accentSoft,
            borderRadius: BorderRadius.circular(size / 3.5)),
        child: Icon(icon, size: size * .52, color: p.accent));
  }
}

class DeskSectionHeading extends StatelessWidget {
  final IconData icon;
  final String title;
  final String? subtitle;
  const DeskSectionHeading(this.icon, this.title, {this.subtitle, super.key});

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    return Row(mainAxisSize: MainAxisSize.min, children: [
      DeskIconTile(icon, size: subtitle == null ? 36 : 42),
      const SizedBox(width: 12),
      Flexible(
          child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
            Text(title,
                style: Theme.of(context).textTheme.titleMedium?.copyWith(
                    color: p.text,
                    fontSize: 18,
                    fontWeight: FontWeight.w600,
                    height: 1.25)),
            if (subtitle != null) ...[
              const SizedBox(height: 4),
              Text(subtitle!,
                  style: TextStyle(color: p.muted, fontSize: 12, height: 1.5)),
            ],
          ])),
    ]);
  }
}
