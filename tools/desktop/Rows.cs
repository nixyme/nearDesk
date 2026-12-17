using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text.RegularExpressions;
using System.Windows;
using System.Windows.Automation;
using UI = System.Windows.Automation.AutomationElement;

// A short-lived, screen-ordered view of this window only. A key is the path of
// child indices in the UIA control view. It is never sufficient to act by itself.
internal sealed class Rows
{
    internal sealed class Cell
    {
        internal UI Element;
        internal int[] Runtime;
        internal Rect Original, Bounds;
        internal string Key, Name, Type;
        internal bool Enabled, Invokable, Protected;
        internal double Center { get { return Bounds.Top + Bounds.Height / 2; } }

        internal object Describe()
        {
            return new { key = Key, name = Desktop.Short(Name), type = Type,
                rect = new[] { Bounds.Left, Bounds.Top, Bounds.Width, Bounds.Height },
                enabled = Enabled, invoke = Invokable };
        }

        internal object Read() { return new { value = Desktop.Short(Name), truncated = Name.Length > 180 }; }

        internal void Invoke()
        {
            object pattern;
            if (!Invokable || !Element.TryGetCurrentPattern(InvokePattern.Pattern, out pattern))
                throw new InvalidOperationException("This cell has no UIA Invoke action.");
            ((InvokePattern)pattern).Invoke();
        }
    }

    sealed class Line
    {
        internal string Token;
        internal Cell[] Cells;
    }

    // Do not request Value, TextPattern, help text, or the contents of editable fields.
    // Hide the entire visual line when a credential label has a separate value cell.
    internal static readonly Regex Sensitive = new Regex(
        @"password|passwd|passphrase|passcode|secret|credential|token|bearer\b|api[ _-]?key|private[ _-]?key|" +
        @"\b(otp|totp|pin|authorization|verification code|recovery code|access key)\b|密码|密钥|口令|验证码|凭证|令牌|助记词|" +
        @"://[^ /]+@|[?&][^=&\s]+=|[a-z0-9_+/=-]{32,}|[a-z0-9_-]{10,}\.[a-z0-9_-]{10,}\.",
        RegexOptions.IgnoreCase | RegexOptions.CultureInvariant, TimeSpan.FromMilliseconds(50));
    readonly List<Line> lines = new List<Line>();
    readonly string window;
    readonly string snapshot = Guid.NewGuid().ToString("N");
    readonly Stopwatch age = new Stopwatch();

    Rows(string window) { this.window = window; }

    internal bool Matches(string target, string id)
    {
        return target == window && id == snapshot && age.ElapsedMilliseconds < 50000;
    }

    [DllImport("user32.dll")] static extern int GetSystemMetrics(int index);

    internal static Rows Capture(UI root, int pid, string window, bool live = false)
    {
        // One provider traversal. Do not query Current on every descendant of an Electron window.
        var cache = new CacheRequest { TreeScope = TreeScope.Subtree, TreeFilter = Automation.ControlViewCondition,
            AutomationElementMode = live ? AutomationElementMode.Full : AutomationElementMode.None };
        foreach (var p in new[] { UI.NameProperty, UI.ControlTypeProperty, UI.IsEnabledProperty,
            UI.ProcessIdProperty, UI.IsPasswordProperty, UI.IsOffscreenProperty, UI.BoundingRectangleProperty,
            UI.IsInvokePatternAvailableProperty }) cache.Add(p);
        var tree = root.GetUpdatedCache(cache);
        var cells = new List<Cell>();
        var screen = new Rect(GetSystemMetrics(76), GetSystemMetrics(77), GetSystemMetrics(78), GetSystemMetrics(79));
        var viewport = Rect.Intersect(screen, tree.Cached.BoundingRectangle);
        Visit(tree, pid, viewport, "", cells, live);
        var result = new Rows(window);
        result.Group(cells);
        result.age.Start();
        return result;
    }

    static void Visit(UI node, int pid, Rect viewport, string path, List<Cell> cells, bool live)
    {
        var info = node.Cached;
        if (info.ProcessId == pid && path.Length != 0)
        {
            bool hide = info.IsPassword || info.ControlType == ControlType.Edit;
            var box = Rect.Intersect(viewport, info.BoundingRectangle);
            if (!info.IsOffscreen && !box.IsEmpty && box.Width >= 1 && box.Height >= 1)
            {
                string name = hide ? "" : info.Name;
                if (info.IsPassword || !String.IsNullOrWhiteSpace(name))
                {
                    bool sensitive = info.IsPassword || name.Length > 4096 || Sensitive.IsMatch(name);
                    cells.Add(new Cell { Element = live ? node : null, Key = path, Original = info.BoundingRectangle,
                        Bounds = box, Name = sensitive ? "" : name, Protected = sensitive,
                        Enabled = info.IsEnabled, Type = info.ControlType.ProgrammaticName.Replace("ControlType.", ""),
                        Invokable = (bool)node.GetCachedPropertyValue(UI.IsInvokePatternAvailableProperty),
                        Runtime = (int[])node.GetCachedPropertyValue(UI.RuntimeIdProperty) });
                }
            }
            if (hide) return;
        }
        var children = node.CachedChildren;
        if (children == null) return;
        string prefix = path.Length == 0 ? "" : path + ".";
        for (int i = 0; i < children.Count; i++)
            Visit(children[i], pid, viewport, prefix + i, cells, live);
    }

    static string Fingerprint(string window, IEnumerable<Cell> cells, SHA256 hash)
    {
        using (var buffer = new MemoryStream())
        using (var w = new BinaryWriter(buffer))
        {
            w.Write(window);
            foreach (var c in cells)
            {
                w.Write(c.Key); w.Write(c.Name); w.Write(c.Type); w.Write(c.Enabled); w.Write(c.Invokable);
                w.Write(c.Runtime.Length);
                foreach (var part in c.Runtime) w.Write(part);
                w.Write(c.Bounds.X); w.Write(c.Bounds.Y); w.Write(c.Bounds.Width); w.Write(c.Bounds.Height);
            }
            var digest = hash.ComputeHash(buffer.GetBuffer(), 0, (int)buffer.Length);
            return BitConverter.ToString(digest, 0, 16).Replace("-", "").ToLowerInvariant();
        }
    }

    void Group(List<Cell> cells)
    {
        // Anchor to the first center, so a tall container cannot chain neighboring lines together.
        cells.Sort((a, b) => a.Center.CompareTo(b.Center));
        using (var hash = SHA256.Create())
        for (int start = 0, end; start < cells.Count; start = end)
        {
            var first = cells[start];
            end = start + 1;
            while (end < cells.Count && cells[end].Center - first.Center <=
                Math.Max(2, Math.Min(8, Math.Min(first.Bounds.Height, cells[end].Bounds.Height) / 3))) end++;
            var band = cells.GetRange(start, end - start);
            if (band.Any(c => c.Protected)) continue;
            var ordered = band.OrderBy(c => c.Bounds.X).ThenBy(c => c.Key, StringComparer.Ordinal).ToArray();
            // A link and its text often expose identical labels and rectangles. Keep the
            // invokable representative, but bind the token to every member of the group.
            var unique = ordered.GroupBy(c => new { c.Name, c.Bounds })
                .Select(g => g.OrderByDescending(c => c.Invokable && c.Enabled).ThenByDescending(c => c.Invokable).First())
                .ToArray();
            lines.Add(new Line { Token = Fingerprint(window, ordered, hash), Cells = unique });
        }
    }

    internal object Page(Step step)
    {
        var matches = String.IsNullOrEmpty(step.text) ? lines : lines.Where(line =>
            line.Cells.Any(c => c.Name.IndexOf(step.text, StringComparison.OrdinalIgnoreCase) >= 0)).ToList();
        int offset = step.offset ?? 0;
        offset = offset < 0 ? Math.Max(0, matches.Count + offset) : Math.Min(matches.Count, offset);
        var page = matches.Skip(offset).Take(step.limit ?? 40)
            .Select(line => new { row = line.Token, cells = line.Cells.Select(c => c.Describe()).ToArray() }).ToArray();
        int next = offset + page.Length;
        return new { snapshot, total = matches.Count, offset, next = next < matches.Count ? (int?)next : null, rows = page };
    }

    internal Cell Resolve(Step step)
    {
        var line = lines.SingleOrDefault(l => l.Token == step.row);
        if (line == null) throw new InvalidOperationException("Row changed or disappeared. Read rows again.");
        var matches = line.Cells.Where(c => (step.key == null || c.Key == step.key) &&
            (step.name == null || c.Name == step.name) && (step.type == null || c.Type == step.type)).ToArray();
        if (matches.Length != 1) throw new InvalidOperationException("Expected one cell in this row. Specify its key.");
        var cell = matches[0];
        if (step.expect != null && cell.Name != step.expect) throw new InvalidOperationException("Cell text changed.");
        if (step.op != "read")
        {
            if (cell.Element == null) throw new InvalidOperationException("A fresh live row is required.");
            var live = cell.Element.Current;
            // A virtualized list can keep the same button object while replacing
            // the record next to it during a slow provider traversal.
            if (line.Cells.Any(c => c.Element.Current.Name != c.Name) ||
                !cell.Enabled || !live.IsEnabled || live.IsPassword || live.IsOffscreen || live.Name != cell.Name ||
                live.BoundingRectangle != cell.Original || !cell.Runtime.SequenceEqual(cell.Element.GetRuntimeId()))
                throw new InvalidOperationException("Target changed or unavailable. Read rows again.");
        }
        return cell;
    }
}
