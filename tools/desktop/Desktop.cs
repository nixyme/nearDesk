using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Linq;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading.Tasks;
using System.Windows.Automation;
using UI = System.Windows.Automation.AutomationElement;
using Scope = System.Windows.Automation.TreeScope;

internal sealed class Request
{
    public string open { get; set; }
    public string app { get; set; }
    public string window { get; set; }
    public Step[] steps { get; set; }
    public bool includeMinimized { get; set; }
}

internal sealed class Step
{
    public string op { get; set; }
    public string id { get; set; }
    public string name { get; set; }
    public string text { get; set; }
    public string expect { get; set; }
    public int? offset { get; set; }
    public int? limit { get; set; }
    public string row { get; set; }
    public string snapshot { get; set; }
    public string key { get; set; }
    public string type { get; set; }
    public string control { get; set; }
    public int? minIdleSeconds { get; set; }
}

internal sealed class Reply
{
    public string host = Environment.MachineName;
    public bool ok;
    public string error;
    public List<object> results = new List<object>();
}

internal static partial class Desktop
{
    public delegate bool Visit(IntPtr window, IntPtr unused);
    [DllImport("user32.dll")] static extern bool EnumWindows(Visit callback, IntPtr unused);
    [DllImport("user32.dll")] static extern bool EnumChildWindows(IntPtr parent, Visit callback, IntPtr unused);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32.dll")] static extern bool IsIconic(IntPtr window);
    [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr window, out int pid);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetWindowText(IntPtr window, StringBuilder text, int n);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetClassName(IntPtr window, StringBuilder text, int n);
    [DllImport("user32.dll")] static extern IntPtr OpenInputDesktop(uint flags, bool inherit, uint access);
    [DllImport("user32.dll")] static extern bool CloseDesktop(IntPtr desktop);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern bool GetUserObjectInformation(IntPtr h, int index, StringBuilder name, int size, out int needed);
    [DllImport("user32.dll")] static extern short GetAsyncKeyState(int key);
    [DllImport("user32.dll")] static extern IntPtr SetThreadDpiAwarenessContext(IntPtr value);
    [DllImport("dwmapi.dll")] static extern int DwmGetWindowAttribute(IntPtr hwnd, int attribute, out int value, int size);

    static readonly int SessionId = Process.GetCurrentProcess().SessionId;
    public static void Initialize() { SetThreadDpiAwarenessContext(new IntPtr(-4)); }

    public static void CheckDesktop()
    {
        if (SessionId == 0 || SessionId != Session.WTSGetActiveConsoleSessionId())
            throw new InvalidOperationException("Console session changed.");
        IntPtr input = OpenInputDesktop(0, false, 1);
        if (input == IntPtr.Zero) throw new InvalidOperationException("Locked or unavailable desktop.");
        try
        {
            var name = new StringBuilder(64);
            int size;
            if (!GetUserObjectInformation(input, 2, name, 128, out size) ||
                !String.Equals(name.ToString(), "Default", StringComparison.OrdinalIgnoreCase))
                throw new InvalidOperationException("Not the normal input desktop.");
        }
        finally { CloseDesktop(input); }
        if (GetAsyncKeyState(27) < 0) throw new OperationCanceledException("Stopped by Escape.");
    }

    static int Pid(IntPtr h) { int pid; GetWindowThreadProcessId(h, out pid); return pid; }

    internal sealed class Target
    {
        public IntPtr Handle;
        public int Owner;
        public long Started;
        public string Token { get { return Handle.ToInt64() + "-" + Owner + "-" + Started; } }

        public void CheckForeground()
        {
            Check();
            if (GetForegroundWindow() != Handle) throw new InvalidOperationException("Window not in foreground.");
        }

        public void Check(bool allowMinimized = false)
        {
            CheckDesktop();
            int cloaked;
            if (!IsWindowVisible(Handle) || (!allowMinimized && IsIconic(Handle)) ||
                DwmGetWindowAttribute(Handle, 14, out cloaked, 4) != 0 || cloaked != 0 ||
                !ContainsProcess(Handle, Owner))
                throw new InvalidOperationException("Window is hidden or changed. Discover again.");
            using (var app = Process.GetProcessById(Owner))
                if (app.StartTime.ToFileTimeUtc() != Started || app.SessionId != SessionId)
                    throw new InvalidOperationException("Application restarted.");
        }
    }

    // UWP content can belong to a child of ApplicationFrameHost.
    static bool ContainsProcess(IntPtr h, int pid)
    {
        if (Pid(h) == pid) return true;
        if (!IsAppFrame(h)) return false;
        bool found = false;
        EnumChildWindows(h, (child, unused) => { found = Pid(child) == pid; return !found; }, IntPtr.Zero);
        return found;
    }

    static bool IsAppFrame(IntPtr h)
    {
        var name = new StringBuilder(64);
        GetClassName(h, name, name.Capacity);
        return name.ToString() == "ApplicationFrameWindow";
    }

    static List<Target> Find(string app, bool includeMinimized)
    {
        var processes = new Dictionary<int, long>();
        foreach (var p in Process.GetProcessesByName(app))
        using (p)
        {
            if (p.SessionId == SessionId) processes[p.Id] = p.StartTime.ToFileTimeUtc();
        }
        var matches = new List<Target>();
        if (processes.Count > 0)
            EnumWindows((h, arg) => {
                int cloaked;
                if (!IsWindowVisible(h) || (!includeMinimized && IsIconic(h)) ||
                    DwmGetWindowAttribute(h, 14, out cloaked, 4) != 0 || cloaked != 0)
                    return true;
                // Enumerate each window once even for browsers with many renderer processes.
                int owner = Pid(h);
                if (!processes.ContainsKey(owner))
                {
                    if (!IsAppFrame(h)) return true;
                    var hosted = new HashSet<int>();
                    EnumChildWindows(h, (child, unused) => {
                        int id = Pid(child);
                        if (processes.ContainsKey(id)) hosted.Add(id);
                        return true;
                    }, IntPtr.Zero);
                    if (hosted.Count != 1) return true;
                    owner = hosted.Single();
                }
                matches.Add(new Target { Handle = h, Owner = owner, Started = processes[owner] });
                return matches.Count < 32;
            }, IntPtr.Zero);
        return matches;
    }

    internal static string Short(string value)
    {
        return value != null && value.Length > 180 ? value.Substring(0, 180) : value;
    }

    static object[] Inspect(UI root, int pid, Step step)
    {
        var result = new List<object>();
        var filter = new AndCondition(new PropertyCondition(UI.ProcessIdProperty, pid),
            new PropertyCondition(UI.IsOffscreenProperty, false), new PropertyCondition(UI.IsPasswordProperty, false));
        var cache = new CacheRequest { AutomationElementMode = AutomationElementMode.None };
        foreach (var property in new[] { UI.NameProperty, UI.AutomationIdProperty, UI.ControlTypeProperty,
                                        UI.IsEnabledProperty, UI.HasKeyboardFocusProperty }) cache.Add(property);
        AutomationElementCollection found;
        using (cache.Activate()) found = root.FindAll(Scope.Descendants, filter);
        int skip = step.offset ?? 0;
        foreach (UI c in found)
        {
            var item = c.Cached;
            if (String.IsNullOrEmpty(item.Name) && String.IsNullOrEmpty(item.AutomationId)) continue;
            if (skip-- > 0) continue;
            result.Add(new { id = Short(item.AutomationId), name = Short(item.Name),
                type = item.ControlType.ProgrammaticName.Replace("ControlType.", ""),
                enabled = item.IsEnabled, focused = item.HasKeyboardFocus });
            if (result.Count == (step.limit ?? 80)) break;
        }
        return result.ToArray();
    }

    static UI One(UI root, int pid, Step step)
    {
        var filter = new List<Condition> { new PropertyCondition(UI.ProcessIdProperty, pid) };
        if (!String.IsNullOrEmpty(step.id)) filter.Add(new PropertyCondition(UI.AutomationIdProperty, step.id));
        if (!String.IsNullOrEmpty(step.name)) filter.Add(new PropertyCondition(UI.NameProperty, step.name));
        if (filter.Count == 1) throw new ArgumentException("Specify a control id or exact name.");
        var found = root.FindAll(Scope.Descendants, new AndCondition(filter.ToArray()));
        if (found.Count != 1) throw new InvalidOperationException("Expected one matching control, found " + found.Count + ".");
        var item = found[0].Current;
        if (item.IsPassword || item.IsOffscreen) throw new InvalidOperationException("Protected or offscreen control.");
        return found[0];
    }

    static string Read(UI control)
    {
        object pattern;
        if (control.Current.IsPassword) throw new InvalidOperationException("Protected control.");
        if (control.TryGetCurrentPattern(ValuePattern.Pattern, out pattern))
            return ((ValuePattern)pattern).Current.Value;
        return control.Current.Name;
    }

    static void Focus(Target target, UI control)
    {
        if (!control.Current.IsKeyboardFocusable || GetForegroundWindow() != target.Handle)
            throw new InvalidOperationException("Control cannot receive focus.");
        if (control.Current.HasKeyboardFocus) return;
        // A provider may acknowledge SetFocus before its GUI thread processes the change.
        var focused = new TaskCompletionSource<bool>();
        var id = control.GetRuntimeId();
        AutomationFocusChangedEventHandler changed = (sender, args) => {
            try
            {
                if (sender is UI && id.SequenceEqual(((UI)sender).GetRuntimeId())) focused.TrySetResult(true);
            }
            catch (ElementNotAvailableException) { }
        };
        Automation.AddAutomationFocusChangedEventHandler(changed);
        try
        {
            target.CheckForeground();
            control.SetFocus();
            if (!control.Current.HasKeyboardFocus) focused.Task.Wait(750);
            if (!control.Current.HasKeyboardFocus || GetForegroundWindow() != target.Handle)
                throw new InvalidOperationException("Focus was not acquired.");
        }
        finally { Automation.RemoveAutomationFocusChangedEventHandler(changed); }
    }

    static object Execute(Target target, Step step, OpenSky sky, ref Rows snapshot)
    {
        if (step.op == "controls") { snapshot = null; return OpenSkyControls.List(target, step); }
        if (step.control != null) { snapshot = null; return OpenSkyControls.Click(target, step); }
        target.Check();
        bool input = step.op == "type" || step.op == "press" || step.op == "scroll";
        if (input) sky.Prepare();
        bool rowAction = step.row != null && step.op != "read";
        if (input || step.op == "focus" || rowAction) target.CheckForeground();
        // A cached page is read-only. Actions discard it and revalidate a live tree below.
        if (step.op == "rows" || (step.row != null && !rowAction))
        {
            if (snapshot == null) snapshot = Rows.Capture(UI.FromHandle(target.Handle), target.Owner, target.Token);
            target.Check();
            if (step.op == "rows") return snapshot.Page(step);
            return snapshot.Resolve(step).Read();
        }
        snapshot = null;
        if (step.op == "findText" || step.op == "clickText")
            return Vision.Find(target, step.text, step.op == "clickText" ? sky : null);
        var root = UI.FromHandle(target.Handle);
        if (step.op == "inspect") return Inspect(root, target.Owner, step);
        if (rowAction)
        {
            var cell = Rows.Capture(root, target.Owner, target.Token, true).Resolve(step);
            target.CheckForeground();
            if (step.op == "scroll")
                Vision.Scroll(target.Handle, cell.Bounds, sky, step.text);
            else
                cell.Invoke();
            return new { sent = step.op, via = step.op == "scroll" ? "OpenSky" : "UIA" };
        }
        UI control = One(root, target.Owner, step);
        var value = step.op == "read" || step.op == "set" || step.op == "type" || step.expect != null ? Read(control) : null;
        if (step.expect != null && value != step.expect)
            throw new InvalidOperationException("Control value changed.");
        if (step.op == "read") return new { value = Short(value), truncated = value != null && value.Length > 180 };
        if (!control.Current.IsEnabled) throw new InvalidOperationException("Control disabled.");
        target.Check();
        if (input)
        {
            if (step.op == "scroll")
                Vision.Scroll(target.Handle, control.Current.BoundingRectangle, sky, step.text);
            else
            {
                if (step.op == "type" && (control.Current.ControlType != ControlType.Edit ||
                    (!String.IsNullOrEmpty(value) && step.expect == null)))
                    throw new ArgumentException("Type requires an edit control and the expected current contents.");
                if (!control.Current.HasKeyboardFocus || control.Current.IsPassword || GetForegroundWindow() != target.Handle)
                    throw new InvalidOperationException("Expected focused, unprotected control.");
                sky.Send(step.op + " " + step.text, step.op);
            }
            return new { sent = step.op, via = "OpenSky" };
        }
        switch (step.op)
        {
            case "focus":
                Focus(target, control);
                break;
            case "click":
                ((InvokePattern)control.GetCurrentPattern(InvokePattern.Pattern)).Invoke();
                break;
            case "set":
                if (step.text == null || (!String.IsNullOrEmpty(value) && step.expect == null))
                    throw new ArgumentException("Supply text and the expected current value before replacing contents.");
                ((ValuePattern)control.GetCurrentPattern(ValuePattern.Pattern)).SetValue(step.text);
                break;
            case "select":
                ((SelectionItemPattern)control.GetCurrentPattern(SelectionItemPattern.Pattern)).Select();
                break;
            case "toggle":
                ((TogglePattern)control.GetCurrentPattern(TogglePattern.Pattern)).Toggle();
                break;
            default: throw new ArgumentException("Unsupported desktop operation.");
        }
        return new { sent = step.op };
    }

    public static void Run(Request request, Reply reply, OpenSky sky, ref Rows snapshot)
    {
        string reuse = request == null || request.steps == null || request.steps.Length == 0 ||
            request.steps[0] == null ? null : request.steps[0].snapshot;
        if (reuse == null) snapshot = null;
        if (request != null && request.open != null)
        {
            if (request.app != null || request.window != null || request.steps != null || request.includeMinimized ||
                !new[] { "calculator", "notepad", "files", "settings", "edge", "word", "excel", "vscode" }.Contains(request.open))
                throw new ArgumentException("Choose one supported application to open.");
            CheckDesktop();
            sky.Prepare();
            CheckDesktop();
            sky.Send("open " + request.open, "open");
            reply.results.Add(new { sent = "open", app = request.open, via = "OpenSky" });
            return;
        }
        if (request == null || String.IsNullOrWhiteSpace(request.app) || request.app.Length > 100)
            throw new ArgumentException("An exact process name without .exe is required.");
        if (request.includeMinimized && (request.window != null || request.steps != null))
            throw new ArgumentException("Use includeMinimized for window discovery only.");
        if (request.steps != null && request.steps.Length == 1 && request.steps[0] != null &&
            (request.steps[0].op == "status" || request.steps[0].op == "activate"))
        {
            snapshot = null;
            reply.results.Add(WindowOperation(request.app, request.window, request.steps[0]));
            return;
        }
        CheckDesktop();
        var targets = Find(request.app, request.includeMinimized);
        if (request.window == null && request.steps == null)
        {
            foreach (var target in targets)
            {
                var title = new StringBuilder(160);
                GetWindowText(target.Handle, title, title.Capacity);
                if (request.includeMinimized)
                    reply.results.Add(new { window = target.Token, title = title.ToString(),
                        foreground = GetForegroundWindow() == target.Handle, minimized = IsIconic(target.Handle) });
                else reply.results.Add(new { window = target.Token, title = title.ToString() });
            }
            return;
        }
        var selected = targets.SingleOrDefault(t => t.Token == request.window);
        if (selected == null) throw new InvalidOperationException("Window changed. Discover again.");
        if (request.steps == null || request.steps.Length < 1 || request.steps.Length > 16)
            throw new ArgumentException("Provide 1 to 16 steps.");
        foreach (var step in request.steps)
        {
            if (step == null) throw new ArgumentException("Missing step.");
            if (step.minIdleSeconds != null || step.op == "status" || step.op == "activate")
                throw new ArgumentException("Use status or activate alone with an optional minIdleSeconds.");
            if (step.control != null && (step.op != "click" || String.IsNullOrWhiteSpace(step.name) ||
                step.id != null || step.row != null || step.expect != null || step.text != null))
                throw new ArgumentException("Use control only with click and the exact button name.");
            if (step.snapshot != reuse || (reuse != null && step.op != "rows"))
                throw new ArgumentException("Use one snapshot only with read-only rows steps.");
            if (step.limit < 1 || step.limit > 200 || (step.op == "inspect" && step.offset < 0) ||
                ((step.offset.HasValue || step.limit.HasValue) && step.op != "rows" && step.op != "inspect"))
                throw new ArgumentException("Use offset and limit (1-200) with rows or inspect.");
            if (step.row != null || step.key != null || step.type != null)
            {
                if (String.IsNullOrEmpty(step.row) || step.id != null ||
                    (String.IsNullOrEmpty(step.name) && String.IsNullOrEmpty(step.key)) ||
                    (step.op != "read" && step.op != "click" && step.op != "scroll"))
                    throw new ArgumentException("Use row with a cell key or name for read, click or scroll.");
            }
            switch (step.op)
            {
                case "controls":
                    if (step.id != null || step.text != null || step.expect != null)
                        throw new ArgumentException("Use controls with an optional exact name.");
                    break;
                case "inspect": case "rows": break;
                case "findText": case "clickText":
                    if (String.IsNullOrWhiteSpace(step.text)) throw new ArgumentException("Specify exact text.");
                    break;
                case "read": case "set": case "click": case "toggle": case "select":
                case "focus": case "type": case "press": case "scroll":
                    if (step.op == "set" && step.text == null) throw new ArgumentException("Missing text.");
                    if (step.op == "type" && (String.IsNullOrWhiteSpace(step.text) || step.text.Length > 256 ||
                        step.text.Any(Char.IsControl) || step.text.TrimEnd() != step.text))
                        throw new ArgumentException("Type accepts 1 to 256 single-line characters without trailing whitespace.");
                    if (step.op == "press" && !new[] { "left", "right", "up", "down", "home", "end", "pageup", "pagedown",
                        "tab", "shift+tab", "ctrl+a", "ctrl+f", "ctrl+home", "ctrl+end" }.Contains(step.text))
                        throw new ArgumentException("Use a navigation key.");
                    if (step.op == "scroll" && step.text != "up" && step.text != "down")
                        throw new ArgumentException("Scroll up or down.");
                    if (step.row == null && String.IsNullOrEmpty(step.id) && String.IsNullOrEmpty(step.name))
                        throw new ArgumentException("Specify a control id or exact name.");
                    break;
                default: throw new ArgumentException("Unsupported desktop operation.");
            }
        }
        if (reuse != null && (snapshot == null || !snapshot.Matches(selected.Token, reuse)))
            throw new InvalidOperationException("Snapshot expired or belongs to another window. Request fresh rows.");
        foreach (var step in request.steps)
            reply.results.Add(Execute(selected, step, sky, ref snapshot));
    }
}
