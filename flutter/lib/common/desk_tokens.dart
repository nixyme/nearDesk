import 'package:flutter/material.dart';

/// Single-source monochrome neutral design system for NearDesk desktop windows.
///
/// Strict 2-layer neutral architecture:
/// - Layer 1 (Chrome): unified `#F5F5F7` (light) / `#121215` (dark) across
///   titlebar, rail, contacts sidebar, footer, and settings navigation
/// - Layer 2 (Content): pure `#FFFFFF` (light) / `#1A1A1F` (dark) for active
///   conversation canvas, elevated cards, inputs, and dialogs
/// - Single monochrome interactive ink (`#18181B` light / `#F4F4F6` dark) for
///   all buttons, switches, checkboxes, radios, focus rings, and active tabs
/// - Color reserved strictly for semantic status (online/warning/error) and the
///   official NearDesk dual-tile brand mark (`#1B2A4A` + `#00C2D1`)
class DeskTokens {
  DeskTokens._();

  /// Locked official brand mark colors (used exclusively in NearDeskBrandMark).
  static const navy = Color(0xFF1B2A4A);
  static const cyan = Color(0xFF00C2D1);

  /// Compatibility aliases retained for upstream-derived call sites.
  static const rail = Color(0xFF121215);
  static const railActive = Color(0xFF26262E);
  static const railMuted = Color(0xFF666670);
  static const mint = cyan;

  /// Unified monochrome interactive ink for light surfaces.
  static const accent = Color(0xFF18181B);

  /// Primary sans-serif family and CJK fallback chain shared across all text and
  /// button styles so Chinese glyphs never fall back to missing-glyph boxes.
  static const fontFamily = 'Barlow';
  static const fontFamilyFallback = [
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
        backgroundColor: p.dark ? const Color(0xFF2A2A32) : const Color(0xFF18181B),
        contentTextStyle: text.bodySmall?.copyWith(color: Colors.white, fontSize: 13),
        shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(10)),
      ),
      radioTheme: RadioThemeData(
        fillColor: WidgetStateProperty.resolveWith((s) =>
            s.contains(WidgetState.disabled)
                ? null
                : s.contains(WidgetState.selected)
                    ? p.ctaBg
                    : p.muted),
      ),
      checkboxTheme: CheckboxThemeData(
        shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(5)),
        side: BorderSide(color: p.outline, width: 1.4),
        fillColor: WidgetStateProperty.resolveWith((s) =>
            s.contains(WidgetState.disabled)
                ? null
                : s.contains(WidgetState.selected)
                    ? p.ctaBg
                    : Colors.transparent),
        checkColor: WidgetStatePropertyAll(p.ctaFg),
      ),
      switchTheme: SwitchThemeData(
        thumbColor: WidgetStateProperty.resolveWith((s) =>
            s.contains(WidgetState.disabled)
                ? null
                : s.contains(WidgetState.selected)
                    ? p.ctaFg
                    : (p.dark ? const Color(0xFF8B8B96) : Colors.white)),
        trackColor: WidgetStateProperty.resolveWith((s) =>
            s.contains(WidgetState.disabled)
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
          color: p.dark ? const Color(0xFF2A2A32) : const Color(0xFF18181B),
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
  Color get railBg => dark ? const Color(0xFF121215) : const Color(0xFFF5F5F7);
  Color get railActive =>
      dark ? const Color(0xFF26262E) : const Color(0xFFE6E6EB);
  Color get railHover =>
      dark ? const Color(0xFF202027) : const Color(0xFFECECF1);
  Color get railIconActive =>
      dark ? const Color(0xFFF4F4F6) : const Color(0xFF141417);
  Color get railMuted =>
      dark ? const Color(0xFF9494A0) : const Color(0xFF666670);
  Color get railDivider =>
      dark ? const Color(0xFF27272F) : const Color(0xFFE5E5EA);

  // Official brand mark tones (reserved for NearDeskBrandMark)
  Color get navy => DeskTokens.navy;
  Color get cyan => DeskTokens.cyan;

  // Layer 1 & Layer 2 surfaces (strictly 2 tiers — zero patchy multi-gray seams)
  Color get background => railBg;
  Color get surface => dark ? const Color(0xFF1A1A1F) : Colors.white;
  Color get surfaceElevated =>
      dark ? const Color(0xFF212128) : Colors.white;
  Color get surfaceAlt =>
      dark ? const Color(0xFF1F1F25) : const Color(0xFFF5F5F7);
  Color get inset =>
      dark ? const Color(0xFF23232A) : const Color(0xFFECECF0);
  Color get field => dark ? const Color(0xFF16161A) : Colors.white;
  Color get border => railDivider;
  Color get outline =>
      dark ? const Color(0xFF383842) : const Color(0xFFD4D4DC);

  // Selection & hover (single neutral zinc scale)
  Color get selected => railActive;
  Color get selectedBorder =>
      dark ? const Color(0xFF34343F) : const Color(0xFFDCDCE3);
  Color get hover => railHover;

  // Typography (strictly 2 neutral inks, WCAG AA >= 5.2:1 everywhere)
  Color get text => railIconActive;
  Color get muted => railMuted;

  // Unified monochrome interactive primary/accent (buttons, switches, focus, tabs)
  Color get ctaBg => dark ? const Color(0xFFF4F4F6) : const Color(0xFF18181B);
  Color get ctaFg => dark ? const Color(0xFF121215) : Colors.white;
  Color get ctaHover =>
      dark ? Colors.white : const Color(0xFF2B2B31);

  Color get accent => ctaBg;
  Color get onAccent => ctaFg;
  Color get accentSoft =>
      dark ? const Color(0xFF282831) : const Color(0xFFEAEAEF);
  Color get accentBorder =>
      dark ? const Color(0xFF383844) : const Color(0xFFDCDCE3);
  Color get navySoft => inset;

  // Semantic status tones ONLY (online/ready, warning/connecting, error/unread)
  Color get success =>
      dark ? const Color(0xFF22C55E) : const Color(0xFF16A34A);
  Color get successSoft =>
      dark ? const Color(0xFF142A1D) : const Color(0xFFECFDF3);
  Color get amber =>
      dark ? const Color(0xFFF59E0B) : const Color(0xFFB45309);
  Color get warningSurface =>
      dark ? const Color(0xFF2C2213) : const Color(0xFFFEF7EC);
  Color get danger =>
      dark ? const Color(0xFFF87171) : const Color(0xFFDC2626);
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

/// Official NearDesk vector dual-tile icon (`icon.svg` geometry: wide left tile
/// + crisp transparent optical seam + narrow right tile).
///
/// Defaults to borderless surface-integrated monochrome (`framed: false`,
/// `monochrome: true`) so the mark blends cleanly into both light alabaster and
/// dark obsidian chrome without a glaring sticker box.
class NearDeskBrandMark extends StatelessWidget {
  final double size;
  final bool framed;
  final bool monochrome;
  const NearDeskBrandMark({
    this.size = 24,
    this.framed = false,
    this.monochrome = true,
    super.key,
  });

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    final leftColor = monochrome ? p.text : DeskTokens.navy;
    final rightColor = monochrome
        ? (p.dark ? const Color(0xFF686874) : const Color(0xFF9696A2))
        : DeskTokens.cyan;
    return SizedBox(
      width: size,
      height: size,
      child: CustomPaint(
        painter: _NearDeskMarkPainter(
          framed: framed,
          dark: p.dark,
          borderColor: p.border,
          leftColor: leftColor,
          rightColor: rightColor,
        ),
      ),
    );
  }
}

class _NearDeskMarkPainter extends CustomPainter {
  final bool framed;
  final bool dark;
  final Color borderColor;
  final Color leftColor;
  final Color rightColor;
  const _NearDeskMarkPainter({
    required this.framed,
    required this.dark,
    required this.borderColor,
    required this.leftColor,
    required this.rightColor,
  });

  @override
  void paint(Canvas canvas, Size size) {
    final side = size.shortestSide;
    if (framed) {
      final cardRect = Offset.zero & size;
      final cardRRect =
          RRect.fromRectAndRadius(cardRect, Radius.circular(side * 0.24));
      canvas.drawRRect(
          cardRRect, Paint()..color = dark ? const Color(0xFF1F1F25) : Colors.white);
      canvas.drawRRect(
        cardRRect.deflate(0.5),
        Paint()
          ..color = borderColor
          ..style = PaintingStyle.stroke
          ..strokeWidth = 1,
      );
    }

    // Faithful `icon.svg` proportions: square bounding box, left:right = 2.07:1,
    // real transparent optical seam (>= 1.4px at small sizes so 16px stays crisp).
    final inset = framed ? side * 0.17 : side * 0.08;
    final inner = side - inset * 2;
    final gap = (inner * 0.095).clamp(1.4, inner * 0.16);
    final usableWidth = inner - gap;
    final leftWidth = usableWidth * (418.0 / (418.0 + 202.0));
    final rightWidth = usableWidth - leftWidth;
    final tileRadius = Radius.circular(inner * 0.15);

    // Left tile (local desk)
    final leftRect = RRect.fromRectAndRadius(
      Rect.fromLTWH(inset, inset, leftWidth, inner),
      tileRadius,
    );
    canvas.drawRRect(leftRect, Paint()..color = leftColor);

    // Right tile (remote desk)
    final rightRect = RRect.fromRectAndRadius(
      Rect.fromLTWH(inset + leftWidth + gap, inset, rightWidth, inner),
      tileRadius,
    );
    canvas.drawRRect(rightRect, Paint()..color = rightColor);
  }

  @override
  bool shouldRepaint(covariant _NearDeskMarkPainter old) =>
      old.framed != framed ||
      old.dark != dark ||
      old.borderColor != borderColor ||
      old.leftColor != leftColor ||
      old.rightColor != rightColor;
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
