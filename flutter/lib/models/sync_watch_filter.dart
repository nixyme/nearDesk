import 'dart:io';
import 'package:path/path.dart' as path;

/// Only a confirmed staging rename may be suppressed. A later edit of the same
/// destination, an unrelated move, or a round without receipts still wakes sync.
class SyncWatchLandings {
  final _observed = <(String, String)>{};
  final _confirmed = <(String, String)>{};
  static final _partialName = RegExp(r'^\.sync-partial-[0-9a-f]{32}$');

  String _key(String value) {
    final normalized = path.normalize(value);
    return Platform.isWindows ? normalized.toLowerCase() : normalized;
  }

  bool defer(FileSystemEvent event) {
    if (event is! FileSystemMoveEvent || event.destination == null ||
        !_partialName.hasMatch(path.basename(event.path))) return false;
    final key = (_key(event.path), _key(event.destination!));
    if (_confirmed.remove(key)) return true;
    if (_observed.length >= 256) return false;
    return _observed.add(key);
  }

  void confirm(String root, String source, String destination) {
    final key = (_key(path.join(root, source)), _key(path.join(root, destination)));
    if (!_observed.remove(key) && _confirmed.length < 256) _confirmed.add(key);
  }

  bool get needsFollowUp => _observed.isNotEmpty;
}

/// Matches the portable names and ignore syntax used by the Rust folder scanner.
class SyncWatchFilter {
  final String root;
  List<String> _patterns = const [];
  int _generation = 0;

  SyncWatchFilter(this.root);

  Future<void> reload() async {
    final generation = ++_generation;
    _patterns = const [];
    try {
      final rules = await File(path.join(root, '.sync-ignore')).readAsLines();
      if (generation == _generation) {
        _patterns = rules.map((line) => line.trim())
            .where((line) => line.isNotEmpty && !line.startsWith('#')).toList();
      }
    } on FileSystemException {
      // A missing or inaccessible ignore file must not suppress ordinary events.
    } on FormatException {
      // The scanner reports malformed UTF-8 in the normal sync result.
    }
  }

  String _relative(String value) {
    final name = value.replaceAll('\\', '/');
    final prefix = root.replaceAll('\\', '/').replaceFirst(RegExp(r'/+$'), '');
    final full = Platform.isWindows ? name.toLowerCase() : name;
    final base = Platform.isWindows ? prefix.toLowerCase() : prefix;
    return full.startsWith('$base/') ? name.substring(prefix.length + 1) : name;
  }

  bool rulesChanged(FileSystemEvent event) => [event.path,
    if (event is FileSystemMoveEvent && event.destination != null) event.destination!
  ].any((value) => _relative(value).toLowerCase() == '.sync-ignore');

  bool ignoreEvent(FileSystemEvent event) => _ignored(_relative(event.path)) &&
      (event is! FileSystemMoveEvent ||
          (event.destination != null && _ignored(_relative(event.destination!))));

  bool _ignored(String relative) {
    var prefix = '';
    for (final part in relative.split('/')) {
      final lower = part.toLowerCase();
      if (lower == '.neardesk-history' || lower == '.sync-ignore' ||
          lower.contains('.sync-partial-') || lower.contains('.sync-conflict-') ||
          (lower.startsWith('.') && lower.contains('.sync-index-'))) return true;
      prefix = prefix.isEmpty ? part : '$prefix/$part';
      if (_patterns.any((p) => _matches(p, prefix) || _matches(p, part))) return true;
    }
    return false;
  }

  static bool _matches(String pattern, String text) {
    final tokens = pattern.runes.toList();
    final chars = text.runes.toList();
    int p = 0, c = 0, star = -1, retry = 0;
    while (c < chars.length) {
      if (p < tokens.length && tokens[p] == 42) {
        star = ++p;
        retry = c;
      } else if (p < tokens.length &&
          (tokens[p] == 63 ? chars[c] != 47 : tokens[p] == chars[c])) {
        p++;
        c++;
      } else if (star >= 0) {
        p = star;
        c = ++retry;
      } else {
        return false;
      }
    }
    while (p < tokens.length && tokens[p] == 42) {
      p++;
    }
    return p == tokens.length;
  }
}
