using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Security.Cryptography;
using System.Text.RegularExpressions;

// ActiveWindow and ControlInfo come directly from Opensky app/controls/windows.js.
// The map is deliberately bounded. It cannot establish uniqueness across a data grid.
internal static class OpenSkyControls
{
    static readonly int Self = Process.GetCurrentProcess().Id;
    // Carry over cleanName in app/controls/map.js as well as the Rows credential filter.
    static readonly Regex Private = new Regex(
        @"[\p{Cc}\p{Cf}@]|://|www\.|sk-|gh[pousr]_|xox[baprs]-|[a-z0-9_-]{26}|(?:\d[ -]?){6}",
        RegexOptions.IgnoreCase | RegexOptions.CultureInvariant, TimeSpan.FromMilliseconds(50));

    internal static bool Safe(ControlInfo item)
    {
        return !String.IsNullOrWhiteSpace(item.name) && item.name.Length <= 96 &&
            !Private.IsMatch(item.name) && !Rows.Sensitive.IsMatch(item.name) &&
            Math.Abs(item.x) <= 1000000 && Math.Abs(item.y) <= 1000000 &&
            item.width >= 1 && item.width <= 1000000 && item.height >= 1 && item.height <= 1000000;
    }

    // Only the center travels in the clear. Bind it to the original UIA runtime IDs,
    // process lifetime, exact label and unrounded bounds. No UIA objects outlive a step.
    internal static string Key(string window, string root, ControlInfo item)
    {
        int x = checked((int)Math.Floor(item.x + item.width / 2));
        int y = checked((int)Math.Floor(item.y + item.height / 2));
        using (var data = new MemoryStream())
        using (var writer = new BinaryWriter(data))
        using (var sha = SHA256.Create())
        {
            writer.Write(window);
            writer.Write(root);
            writer.Write(item.id);
            writer.Write(item.name);
            writer.Write(item.role);
            writer.Write(item.x);
            writer.Write(item.y);
            writer.Write(item.width);
            writer.Write(item.height);
            data.Position = 0;
            return x.ToString(CultureInfo.InvariantCulture) + "." + y.ToString(CultureInfo.InvariantCulture) +
                "." + BitConverter.ToString(sha.ComputeHash(data)).Replace("-", "");
        }
    }

    static ActiveWindow Open(Desktop.Target target)
    {
        target.CheckForeground();
        var view = new ActiveWindow(Self);
        Check(target, view);
        return view;
    }

    static void Check(Desktop.Target target, ActiveWindow view)
    {
        target.CheckForeground();
        if (!view.Active()) throw new InvalidOperationException("OpenSky foreground changed.");
    }

    internal static object List(Desktop.Target target, Step step)
    {
        var timer = Stopwatch.StartNew();
        var view = Open(target);
        view.Walk();
        Check(target, view);
        var ids = new HashSet<string>();
        var items = new List<object>();
        foreach (var item in view.controls)
        {
            if (!Safe(item)) continue;
            if (!ids.Add(item.id)) throw new InvalidOperationException("Ambiguous OpenSky control identity.");
            if (step.name != null && step.name != item.name) continue;
            items.Add(new { item.name, item.role, rect = new[] { item.x, item.y, item.width, item.height },
                control = item.role == "button" ? Key(target.Token, view.window, item) : null });
        }
        return new { via = "OpenSky", bounded = true, elapsedMs = timer.ElapsedMilliseconds, controls = items };
    }

    internal static ActiveWindow Probe(Desktop.Target target, int x, int y)
    {
        var view = Open(target);
        view.Probe(x, y);
        Check(target, view);
        return view;
    }

    internal static void Press(Desktop.Target target, ActiveWindow view)
    {
        Check(target, view);
        if (Desktop.InputHeld()) throw new InvalidOperationException("Mouse or keyboard in use.");
        if (!view.Press()) throw new InvalidOperationException("OpenSky button changed or unavailable.");
    }

    internal static object Click(Desktop.Target target, Step step)
    {
        var timer = Stopwatch.StartNew();
        var parts = step.control.Split('.');
        int x, y;
        if (parts.Length != 3 || parts[2].Length != 64 ||
            !Int32.TryParse(parts[0], NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out x) ||
            !Int32.TryParse(parts[1], NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out y))
            throw new ArgumentException("Invalid OpenSky button reference.");
        var view = Probe(target, x, y);
        var item = view.controls.Count == 1 ? view.controls[0] : null;
        if (item == null || item.role != "button" || !Safe(item) || item.name != step.name ||
            Key(target.Token, view.window, item) != step.control)
            throw new InvalidOperationException("OpenSky button changed. Discover again.");
        Press(target, view);
        return new { sent = "click", via = "OpenSky", method = "UIA", elapsedMs = timer.ElapsedMilliseconds };
    }
}
