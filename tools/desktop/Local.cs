// A task owns its stdin/stdout pipes, row snapshot and lazy Opensky process.
// No scheduler, listener or remote connection in this build.
using System;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Windows.Automation;
using Microsoft.Win32.SafeHandles;
using Point = System.Drawing.Point;
using UI = System.Windows.Automation.AutomationElement;

internal static partial class Session
{
    public static int Main(string[] args)
    {
        Console.SetOut(new StreamWriter(Console.OpenStandardOutput(), Utf8) { AutoFlush = true });
        Console.SetError(new StreamWriter(Console.OpenStandardError(), Utf8) { AutoFlush = true });
        if (args.Length != 1 || (args[0] != "--stdio" && args[0] != "--check"))
        {
            Console.WriteLine(@"OpenSky-Local --check     Check the Opensky CLI without sending desktop input.
OpenSky-Local --stdio     One UTF-8 JSON request and reply per line. Stops on error, EOF or 60s idle.
Discover windows          {""app"":""msedge""}
Use a returned window     {""app"":""msedge"",""window"":""<token>"",""steps"":[{""op"":""rows"",""limit"":10}]}
Send up to 16 steps per line. To wait for a new label, end the batch with
{""op"":""waitChanges"",""expect"":""<label>"",""waitMs"":1500}. An unverified change stops the queue.
For one guarded button click, combine exact checks, click and a NEW confirmation label in one steps array
[{""op"":""read"",""id"":""quantity"",""expect"":""1""},{""op"":""requireSelected"",""name"":""Black""},
 {""op"":""click"",""name"":""Apply""},{""op"":""waitFor"",""name"":""Changes saved"",""waitMs"":2000}]
Use a unique name or id for every check. A timeout after clicking is an unknown outcome. Do not replay.");
            return args.Length == 1 && args[0] == "--help" ? 0 : 1;
        }
        try
        {
            using (var sky = new OpenSky())
            {
                if (args[0] == "--check")
                {
                    sky.Prepare();
                    Console.WriteLine(Json.Serialize(new Reply { ok = true }));
                    return 0;
                }
                var input = new SafeFileHandle(GetStdHandle(-10), false);
                using (var reader = new StreamReader(new FileStream(input, FileAccess.Read, 4096, false), Utf8))
                {
                    Desktop.Initialize();
                    Rows snapshot = null;
                    while (true)
                    {
                        var line = reader.ReadLineAsync();
                        if (!line.Wait(IdleMs) || line.Result == null) return 0;
                        Request request;
                        try
                        {
                            if (line.Result.Length == 0 || Utf8.GetByteCount(line.Result) > 16384) throw new ArgumentException();
                            request = Json.Deserialize<Request>(line.Result);
                        }
                        catch (Exception)
                        {
                            Console.WriteLine(Json.Serialize(new Reply { error = "Invalid request. Use one JSON object up to 16384 UTF-8 bytes." }));
                            return 2;
                        }
                        bool ok;
                        Console.WriteLine(Execute(request, sky, ref snapshot, out ok));
                        if (!ok) return 2;
                    }
                }
            }
        }
        catch (Exception e) { Console.Error.WriteLine(e.Message); return 1; }
    }
}

internal static partial class Desktop
{
    // A visible option label alone does not establish that it is selected.
    static bool Selected(UI option)
    {
        object pattern;
        if (option.TryGetCurrentPattern(SelectionItemPattern.Pattern, out pattern))
            return ((SelectionItemPattern)pattern).Current.IsSelected;
        return option.TryGetCurrentPattern(TogglePattern.Pattern, out pattern) &&
            ((TogglePattern)pattern).Current.ToggleState == ToggleState.On;
    }

    // Chromium's Invoke can block the caller for two seconds. Only deliver a
    // pointer pair to a verified renderer. Never send a second click on failure.
    internal static string ClickButton(IntPtr handle, UI button, Action<Rows.Cell, Point> verifyHit)
    {
        var info = button.Current;
        if (info.FrameworkId != "Chrome" || !WebId(button.GetRuntimeId(), false))
        {
            ((InvokePattern)button.GetCurrentPattern(InvokePattern.Pattern)).Invoke();
            return "UIA";
        }
        var box = info.BoundingRectangle;
        var cell = new Rows.Cell { Element = button, Name = info.Name, Original = box,
            Bounds = box, Runtime = button.GetRuntimeId() };
        var point = Center(cell);
        verifyHit(cell, point);
        WebPointer(handle, cell, point, true);
        return "Chromium";
    }

    static void VerifiedClick(Target target, Step[] steps, Reply reply)
    {
        target.CheckForeground();
        var pointer = Vision.Pointer();
        VerifiedClick(UI.FromHandle(target.Handle), target.Owner, steps, reply, target.CheckForeground,
            button => ClickButton(target.Handle, button, (cell, point) => {
                CheckHit(target, cell, point, pointer);
                target.CheckForeground();
                Vision.CheckPoint(target.Handle, point, pointer);
            }));
    }

    // Match all preconditions in one traversal. Do not send a full page, edit
    // values or UI event payloads to the model just to decide whether to click.
    internal static void VerifiedClick(UI root, int pid, Step[] steps, Reply reply, Action checkWindow, Func<UI, string> send)
    {
        int click = steps.Length - 2;
        if (click < 0) throw new ArgumentException("Use click immediately before waitFor.");
        var timer = Stopwatch.StartNew();
        var filters = new Condition[steps.Length];
        for (int i = 0; i < steps.Length; i++)
        {
            var s = steps[i];
            if (s == null || s.row != null || s.key != null || s.snapshot != null || s.control != null ||
                s.type != null || s.offset != null || s.limit != null || s.minIdleSeconds != null || s.text != null ||
                (s.id != null && String.IsNullOrWhiteSpace(s.id)) || (s.name != null && String.IsNullOrWhiteSpace(s.name)) ||
                (s.op == "read" ? s.expect == null : s.expect != null) || (s.op != "waitFor" && s.waitMs != null) ||
                (i < click && s.op != "read" && s.op != "requireSelected") ||
                (i == click && (s.op != "click" || s.name == null)) ||
                (i > click && (s.op != "waitFor" || s.name == null || s.waitMs < 0 || s.waitMs > Rows.MaxWaitMs)))
                throw new ArgumentException("Use exact checks, one named click and waitFor with a new label.");
            filters[i] = Selector(pid, s);
        }
        var last = steps.Last();
        var cache = new CacheRequest();
        foreach (var prop in new[] { UI.AutomationIdProperty, UI.NameProperty, UI.IsPasswordProperty, UI.IsOffscreenProperty })
            cache.Add(prop);
        AutomationElementCollection matches;
        using (cache.Activate()) matches = root.FindAll(TreeScope.Descendants, new OrCondition(filters));
        var controls = new UI[steps.Length];
        foreach (UI element in matches)
        {
            var info = element.Cached;
            for (int i = 0; i < steps.Length; i++)
            {
                var s = steps[i];
                if ((s.id != null && info.AutomationId != s.id) || (s.name != null && info.Name != s.name)) continue;
                if (i > click || controls[i] != null || info.IsPassword || info.IsOffscreen)
                    throw new InvalidOperationException("Ambiguous, protected, hidden or already confirmed. No click sent.");
                controls[i] = element;
            }
        }
        if (controls.Take(click + 1).Any(c => c == null)) throw new InvalidOperationException("Required control missing. No click sent.");
        using (var watch = new Rows.Watch(root, last.waitMs ?? Rows.DefaultWaitMs))
        {
            var receipt = filters.Last();
            if (root.FindFirst(TreeScope.Descendants, receipt) != null)
                throw new InvalidOperationException("Confirmation already present. No click sent.");
            for (int i = 0; i <= click; i++)
            {
                var s = steps[i];
                var c = controls[i];
                var info = c.Current;
                if (info.IsPassword || info.IsOffscreen || !info.IsEnabled || info.ProcessId != pid ||
                    (s.name != null && info.Name != s.name) || (s.id != null && info.AutomationId != s.id) ||
                    (s.op == "read" && Read(c) != s.expect) || (s.op == "requireSelected" && !Selected(c)))
                    throw new InvalidOperationException("Check failed at step " + (i + 1) + ". No click sent.");
            }
            var button = controls[click];
            if (button.Current.ControlType != ControlType.Button)
                throw new InvalidOperationException("Expected a button. No click sent.");
            checkWindow();
            if (InputHeld()) throw new InvalidOperationException("Mouse or keyboard in use.");
            long before = timer.ElapsedMilliseconds;
            string via = send(button);
            reply.results.Add(new { sent = "click", via, checks = click, beforeClickMs = before });
            if (!watch.Until(() => {
                checkWindow();
                var visible = root.FindAll(TreeScope.Descendants, receipt);
                return visible.Count == 1 && !visible[0].Current.IsPassword && !visible[0].Current.IsOffscreen;
            })) throw new InvalidOperationException("Click sent, confirmation missing. Outcome unknown. Do not replay.");
            checkWindow();
        }
        reply.results.Add(new { verified = true, elapsedMs = timer.ElapsedMilliseconds });
    }
}
