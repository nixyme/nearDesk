import 'package:flutter/material.dart';

/// Shared desktop canvas, surfaces, typography and controls.
class DeskTokens {
  DeskTokens._();

  static const navy = Color(0xFF203653);
  static const cyan = Color(0xFF45DCE6);

  /// Compatibility aliases retained for upstream-derived call sites.
  static const rail = Color(0xFF111A28);
  static const railActive = Color(0xFF203653);
  static const railMuted = Color(0xFF576D84);
  static const mint = cyan;

  static const accent = Color(0xFF1C3048);

  /// Primary sans-serif family and CJK fallback chain shared across all text and
  /// button styles so Chinese glyphs never fall back to missing-glyph boxes.
  static const fontFamily = 'Segoe UI Variable Text';
  static const fontFamilyFallback = [
    'Microsoft YaHei UI',
    'Segoe UI',
    'Microsoft YaHei',
    'PingFang SC',
    'Noto Sans CJK SC',
  ];

  /// Primary monospace style for device IDs, IP addresses, and filesystem paths.
  static const mono = TextStyle(
    fontFamily: 'Consolas',
    fontFamilyFallback: [
      'Cascadia Mono',
      'SFMono-Regular',
      'monospace',
      ...fontFamilyFallback,
    ],
    fontSize: 12,
    fontFeatures: [FontFeature.tabularFigures()],
  );

  static const Duration fast = Duration(milliseconds: 140);

  static ThemeData theme(ThemeData base, [DeskPalette? palette]) {
    if (palette == null && base.extension<DeskPalette>() != null) return base;
    final p = palette ?? DeskPalette(base.brightness == Brightness.dark);
    final colors = base.colorScheme.copyWith(
      primary: p.ctaBg,
      onPrimary: p.ctaFg,
      secondary: p.accent,
      onSecondary: p.onAccent,
      primaryContainer: p.inset,
      onPrimaryContainer: p.text,
      secondaryContainer: p.inset,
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
      onError: Colors.white,
    );
    final text = base.textTheme.apply(
      fontFamily: fontFamily,
      fontFamilyFallback: fontFamilyFallback,
      bodyColor: p.text,
      displayColor: p.text,
    );
    final control =
        RoundedRectangleBorder(borderRadius: BorderRadius.circular(8));
    OutlineInputBorder field(Color color, [double width = 1]) =>
        OutlineInputBorder(
          borderRadius: BorderRadius.circular(9),
          borderSide: BorderSide(color: color, width: width),
        );
    final popup = RoundedRectangleBorder(
      borderRadius: BorderRadius.circular(11),
      side: BorderSide(color: p.border),
    );
    return base.copyWith(
      extensions: [
        ...base.extensions.values
            .where((extension) => extension is! DeskPalette),
        p,
      ],
      colorScheme: colors,
      primaryColor: p.ctaBg,
      scaffoldBackgroundColor: p.background,
      canvasColor: p.surface,
      cardColor: p.surface,
      dialogBackgroundColor: p.surface,
      dividerColor: p.border,
      hintColor: p.muted,
      hoverColor: p.hover,
      focusColor: p.text.withOpacity(.08),
      splashColor: p.text.withOpacity(.05),
      highlightColor: Colors.transparent,
      textTheme: text.copyWith(
        titleLarge: text.titleLarge?.copyWith(
            fontSize: 19, fontWeight: FontWeight.w600, letterSpacing: -.3),
        titleMedium: text.titleMedium?.copyWith(
            fontSize: 15, fontWeight: FontWeight.w600, letterSpacing: -.1),
        titleSmall: text.titleSmall
            ?.copyWith(fontSize: 13.5, fontWeight: FontWeight.w600),
        bodyMedium: text.bodyMedium?.copyWith(fontSize: 13.5, height: 1.5),
        bodySmall: text.bodySmall
            ?.copyWith(fontSize: 12, color: p.muted, height: 1.45),
        labelLarge: text.labelLarge
            ?.copyWith(fontSize: 13, fontWeight: FontWeight.w600),
      ),
      iconTheme: base.iconTheme.copyWith(color: p.muted, size: 18),
      appBarTheme: base.appBarTheme.copyWith(
        backgroundColor: p.surface,
        foregroundColor: p.text,
        elevation: 0,
      ),
      dividerTheme: DividerThemeData(color: p.border, thickness: 1, space: 1),
      cardTheme: CardTheme(
        color: p.surface,
        elevation: 0,
        surfaceTintColor: Colors.transparent,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(12),
          side: BorderSide(color: p.border),
        ),
      ),
      dialogTheme: DialogTheme(
        backgroundColor: p.surface,
        surfaceTintColor: Colors.transparent,
        elevation: 0,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(14),
          side: BorderSide(color: p.outline),
        ),
        titleTextStyle: text.titleLarge?.copyWith(
            color: p.text, fontSize: 17, fontWeight: FontWeight.w600),
        contentTextStyle: text.bodyMedium
            ?.copyWith(color: p.text, fontSize: 13.5, height: 1.55),
      ),
      inputDecorationTheme: InputDecorationTheme(
        isDense: true,
        filled: true,
        fillColor: p.field,
        contentPadding:
            const EdgeInsets.symmetric(horizontal: 12, vertical: 11),
        hintStyle: text.bodyMedium?.copyWith(color: p.muted, fontSize: 13),
        labelStyle: text.bodyMedium?.copyWith(color: p.muted, fontSize: 13),
        floatingLabelStyle: text.bodySmall
            ?.copyWith(color: p.text, fontWeight: FontWeight.w600),
        border: field(p.outline),
        enabledBorder: field(p.border),
        disabledBorder: field(p.border),
        focusedBorder: field(p.accent, 1.4),
        errorBorder: field(p.danger),
        focusedErrorBorder: field(p.danger, 1.5),
      ),
      elevatedButtonTheme: ElevatedButtonThemeData(
        style: ElevatedButton.styleFrom(
          backgroundColor: p.ctaBg,
          foregroundColor: p.ctaFg,
          disabledBackgroundColor: p.inset,
          disabledForegroundColor: p.muted,
          elevation: 0,
          shadowColor: Colors.transparent,
          shape: control,
          padding: const EdgeInsets.symmetric(horizontal: 15, vertical: 10),
          textStyle: text.labelLarge?.copyWith(
            fontSize: 13,
            fontWeight: FontWeight.w600,
          ),
        ),
      ),
      filledButtonTheme: FilledButtonThemeData(
        style: FilledButton.styleFrom(
          elevation: 0,
          shape: control,
          padding: const EdgeInsets.symmetric(horizontal: 15, vertical: 10),
          textStyle: text.labelLarge?.copyWith(
            fontSize: 13,
            fontWeight: FontWeight.w600,
          ),
        ),
      ),
      outlinedButtonTheme: OutlinedButtonThemeData(
        style: OutlinedButton.styleFrom(
          foregroundColor: p.text,
          backgroundColor: p.surface,
          side: BorderSide(color: p.outline),
          shape: control,
          padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
          textStyle: text.labelLarge?.copyWith(
            fontSize: 13,
            fontWeight: FontWeight.w500,
          ),
        ),
      ),
      textButtonTheme: TextButtonThemeData(
        style: TextButton.styleFrom(
          foregroundColor: p.text,
          shape: control,
          padding: const EdgeInsets.symmetric(horizontal: 11, vertical: 8),
          textStyle: text.labelLarge?.copyWith(
            fontSize: 13,
            fontWeight: FontWeight.w500,
          ),
        ),
      ),
      listTileTheme: base.listTileTheme.copyWith(
        iconColor: p.muted,
        textColor: p.text,
        selectedColor: p.text,
        selectedTileColor: p.selected,
        shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(9)),
      ),
      popupMenuTheme: base.popupMenuTheme.copyWith(
        color: p.surfaceElevated,
        surfaceTintColor: Colors.transparent,
        elevation: 6,
        shadowColor: Colors.black.withOpacity(p.dark ? .45 : .10),
        shape: popup,
        textStyle: text.bodyMedium?.copyWith(color: p.text, fontSize: 13),
      ),
      menuTheme: MenuThemeData(
        style: MenuStyle(
          backgroundColor: WidgetStatePropertyAll(p.surfaceElevated),
          surfaceTintColor: const WidgetStatePropertyAll(Colors.transparent),
          elevation: const WidgetStatePropertyAll(6),
          shape: WidgetStatePropertyAll(popup),
        ),
      ),
      menuBarTheme: MenuBarThemeData(
        style: MenuStyle(backgroundColor: WidgetStatePropertyAll(p.surface)),
      ),
      snackBarTheme: SnackBarThemeData(
        behavior: SnackBarBehavior.floating,
        backgroundColor:
            p.dark ? const Color(0xFF2B425D) : const Color(0xFF1C3048),
        contentTextStyle:
            text.bodySmall?.copyWith(color: Colors.white, fontSize: 13),
        shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(10)),
      ),
      radioTheme: RadioThemeData(
        fillColor: WidgetStateProperty.resolveWith(
            (s) => s.contains(WidgetState.disabled)
                ? null
                : s.contains(WidgetState.selected)
                    ? p.ctaBg
                    : p.muted),
      ),
      checkboxTheme: CheckboxThemeData(
        shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(5)),
        side: BorderSide(color: p.outline, width: 1.4),
        fillColor: WidgetStateProperty.resolveWith(
            (s) => s.contains(WidgetState.disabled)
                ? null
                : s.contains(WidgetState.selected)
                    ? p.ctaBg
                    : Colors.transparent),
        checkColor: WidgetStatePropertyAll(p.ctaFg),
      ),
      switchTheme: SwitchThemeData(
        thumbColor: WidgetStateProperty.resolveWith(
            (s) => s.contains(WidgetState.disabled)
                ? null
                : s.contains(WidgetState.selected)
                    ? p.ctaFg
                    : (p.dark ? const Color(0xFF8B8B96) : Colors.white)),
        trackColor: WidgetStateProperty.resolveWith((s) => s
                .contains(WidgetState.disabled)
            ? null
            : s.contains(WidgetState.selected)
                ? p.ctaBg
                : (p.dark ? const Color(0xFF2C2C35) : const Color(0xFFD8D8E0))),
        trackOutlineColor: const WidgetStatePropertyAll(Colors.transparent),
      ),
      sliderTheme: base.sliderTheme.copyWith(
        activeTrackColor: p.ctaBg,
        thumbColor: p.ctaBg,
        inactiveTrackColor: p.border,
        overlayColor: p.text.withOpacity(.08),
      ),
      progressIndicatorTheme: ProgressIndicatorThemeData(
        color: p.accent,
        linearTrackColor: p.inset,
      ),
      tabBarTheme: base.tabBarTheme.copyWith(
        labelColor: p.text,
        unselectedLabelColor: p.muted,
        indicatorColor: p.text,
      ),
      tooltipTheme: base.tooltipTheme.copyWith(
        waitDuration: const Duration(milliseconds: 380),
        decoration: BoxDecoration(
          color: p.dark ? const Color(0xFF2B425D) : const Color(0xFF1C3048),
          borderRadius: BorderRadius.circular(7),
          border: p.dark ? Border.all(color: p.border) : null,
        ),
        textStyle: text.bodySmall
            ?.copyWith(color: Colors.white, fontSize: 12, height: 1.4),
        padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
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

  // Layer 1: unified chrome canvas (titlebar, rail, sidebar, footer, settings nav)
  Color get railBg => dark ? const Color(0xFF111A28) : const Color(0xFFEFF5FB);
  Color get railActive =>
      dark ? const Color(0xFF203653) : const Color(0xFFD6E8F7);
  Color get railHover =>
      dark ? const Color(0xFF25374B) : const Color(0xFFE1EDF8);
  Color get railIconActive =>
      dark ? const Color(0xFFE6EFFC) : const Color(0xFF182B42);
  Color get railMuted =>
      dark ? const Color(0xFFA3B6CD) : const Color(0xFF576D84);
  Color get railDivider =>
      dark ? const Color(0xFF303F52) : const Color(0xFFD6E3EE);

  Color get navy => DeskTokens.navy;
  Color get cyan => DeskTokens.cyan;

  Color get background => railBg;
  Color get surface => dark ? const Color(0xFF1C2637) : Colors.white;
  Color get surfaceElevated => dark ? const Color(0xFF24344A) : Colors.white;
  Color get surfaceAlt =>
      dark ? const Color(0xFF1F2D40) : const Color(0xFFEFF5FB);
  Color get inset => dark ? const Color(0xFF26374D) : const Color(0xFFE4EFF8);
  Color get field => dark ? const Color(0xFF152131) : Colors.white;
  Color get border => railDivider;
  Color get outline => dark ? const Color(0xFF405064) : const Color(0xFFB8CADB);

  Color get selected => railActive;
  Color get selectedBorder =>
      dark ? const Color(0xFF466281) : const Color(0xFFB1CEDF);
  Color get hover => railHover;

  Color get text => railIconActive;
  Color get muted => railMuted;

  Color get ctaBg => dark ? const Color(0xFFE6EFFC) : const Color(0xFF1C3048);
  Color get ctaFg => dark ? const Color(0xFF111A28) : Colors.white;
  Color get ctaHover => dark ? Colors.white : const Color(0xFF254462);

  Color get body => dark ? const Color(0xFFCEDBEC) : text;
  Color get wire => dark ? const Color(0xFF34CFDB) : const Color(0xFF008C99);
  Color get accent => success;
  Color get onAccent => dark ? navy : Colors.white;
  Color get accentSoft =>
      dark ? const Color(0xFF1A3946) : const Color(0xFFDBF3F6);
  Color get accentBorder =>
      dark ? const Color(0xFF31616F) : const Color(0xFFB1CEDF);
  Color get navySoft => inset;

  Color get success => dark ? const Color(0xFF60E2E8) : const Color(0xFF006F78);
  Color get successSoft =>
      dark ? const Color(0xFF1A3946) : const Color(0xFFDBF3F6);
  Color get amber => dark ? const Color(0xFFF59E0B) : const Color(0xFFB45309);
  Color get warningSurface =>
      dark ? const Color(0xFF2C2213) : const Color(0xFFFEF7EC);
  Color get danger => dark ? const Color(0xFFF87171) : const Color(0xFFDC2626);
  Color get dangerSoft =>
      dark ? const Color(0xFF31181C) : const Color(0xFFFEF2F2);

  List<BoxShadow> get cardShadow => dark
      ? const []
      : const [
          BoxShadow(
            color: Color(0x06000000),
            blurRadius: 10,
            offset: Offset(0, 1),
          ),
        ];

  List<BoxShadow> get subtleShadow => dark
      ? const []
      : const [
          BoxShadow(
            color: Color(0x05000000),
            blurRadius: 5,
            offset: Offset(0, 1),
          ),
        ];

  List<BoxShadow> get floatingShadow => dark
      ? const [
          BoxShadow(
            color: Color(0x38000000),
            blurRadius: 16,
            offset: Offset(0, 4),
          ),
        ]
      : const [
          BoxShadow(
            color: Color(0x0C000000),
            blurRadius: 18,
            offset: Offset(0, 4),
          ),
        ];

  @override
  DeskPalette copyWith({bool? dark}) => DeskPalette(dark ?? this.dark);

  @override
  DeskPalette lerp(DeskPalette? other, double t) =>
      t < .5 ? this : other ?? this;
}

class NearDeskBrandMark extends StatelessWidget {
  final double size;
  final bool framed;
  const NearDeskBrandMark({this.size = 24, this.framed = false, super.key});

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    final mark = CustomPaint(
        size: Size(size, size * 27 / 34),
        painter: _BrandPainter(p.text, p.surface));
    return framed
        ? DecoratedBox(
            decoration: BoxDecoration(
                color: p.surface,
                border: Border.all(color: p.border),
                borderRadius: BorderRadius.circular(9)),
            child: Padding(padding: const EdgeInsets.all(6), child: mark))
        : mark;
  }

  static void paintMark(Canvas canvas, Color ink, Color surface) {
    final paint = Paint()..color = ink;
    const r = Radius.circular(4);
    canvas.drawRRect(
        RRect.fromRectAndCorners(const Rect.fromLTWH(0, 1, 15, 25),
            topLeft: r, bottomLeft: r),
        paint);
    canvas.drawRRect(
        RRect.fromRectAndCorners(const Rect.fromLTWH(19, 1, 15, 25),
            topRight: r, bottomRight: r),
        paint..color = DeskTokens.cyan);
    paint
      ..style = PaintingStyle.stroke
      ..strokeCap = StrokeCap.round
      ..strokeJoin = StrokeJoin.round
      ..strokeWidth = 2.4;
    canvas.drawPath(
        Path()
          ..moveTo(7, 9)
          ..lineTo(11.5, 13.5)
          ..lineTo(7, 18),
        paint..color = surface);
    canvas.drawPath(
        Path()
          ..moveTo(27, 9)
          ..lineTo(22.5, 13.5)
          ..lineTo(27, 18),
        paint..color = DeskTokens.navy);
  }
}

class _BrandPainter extends CustomPainter {
  final Color ink, surface;
  const _BrandPainter(this.ink, this.surface);
  @override
  void paint(Canvas canvas, Size size) {
    canvas.save();
    canvas.scale(size.width / 34, size.height / 27);
    NearDeskBrandMark.paintMark(canvas, ink, surface);
    canvas.restore();
  }

  @override
  bool shouldRepaint(_BrandPainter old) =>
      ink != old.ink || surface != old.surface;
}

/// Restrained neutral icon container for objects (folders, files, devices).
class DeskIconTile extends StatelessWidget {
  final IconData icon;
  final double size;
  final Color? color;
  final Color? backgroundColor;
  const DeskIconTile(
    this.icon, {
    this.size = 36,
    this.color,
    this.backgroundColor,
    super.key,
  });

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    final fg = color ?? p.text;
    final bg = backgroundColor ?? p.inset;
    return Container(
      width: size,
      height: size,
      alignment: Alignment.center,
      decoration: BoxDecoration(
        color: bg,
        borderRadius: BorderRadius.circular(size * .26),
        border: Border.all(
          color: color == null ? p.border : fg.withOpacity(.20),
        ),
      ),
      child: Icon(icon, size: size * .48, color: fg),
    );
  }
}

/// Quiet minimal status pill with optional leading indicator dot.
class DeskStatusBadge extends StatelessWidget {
  final String label;
  final Color color;
  final Color? backgroundColor;
  final bool showDot;
  final double fontSize;
  const DeskStatusBadge({
    required this.label,
    required this.color,
    this.backgroundColor,
    this.showDot = false,
    this.fontSize = 11.5,
    super.key,
  });

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 9, vertical: 4),
      decoration: BoxDecoration(
        color: backgroundColor ?? p.inset,
        borderRadius: BorderRadius.circular(999),
        border: Border.all(color: p.border),
      ),
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          if (showDot) ...[
            Container(
              width: 6,
              height: 6,
              decoration: BoxDecoration(color: color, shape: BoxShape.circle),
            ),
            const SizedBox(width: 6),
          ],
          Text(
            label,
            style: TextStyle(
              color: showDot ? p.text : color,
              fontSize: fontSize,
              fontWeight: FontWeight.w500,
              height: 1.2,
            ),
          ),
        ],
      ),
    );
  }
}

/// Pure typographic section heading — no decorative pastel box clutter.
class DeskSectionHeading extends StatelessWidget {
  final IconData icon;
  final String title;
  final String? subtitle;
  const DeskSectionHeading(this.icon, this.title, {this.subtitle, super.key});

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    if (subtitle == null) {
      return Row(mainAxisSize: MainAxisSize.min, children: [
        Icon(icon, size: 19, color: p.muted),
        const SizedBox(width: 9),
        Flexible(
          child: Text(
            title,
            style: Theme.of(context).textTheme.titleMedium?.copyWith(
                  color: p.text,
                  fontSize: 17,
                  fontWeight: FontWeight.w600,
                  letterSpacing: -.2,
                  height: 1.25,
                ),
          ),
        ),
      ]);
    }
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Text(
          title,
          style: Theme.of(context).textTheme.titleLarge?.copyWith(
                color: p.text,
                fontSize: 19,
                fontWeight: FontWeight.w600,
                letterSpacing: -.3,
                height: 1.25,
              ),
        ),
        const SizedBox(height: 4),
        Text(
          subtitle!,
          style: TextStyle(color: p.muted, fontSize: 12.5, height: 1.45),
        ),
      ],
    );
  }
}
