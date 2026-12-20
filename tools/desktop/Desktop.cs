using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Linq;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading.Tasks;
using System.Windows.Automation;
using Microsoft.Win32.SafeHandles;
using UI = System.Windows.Automation.AutomationElement;
using Scope = System.Windows.Automation.TreeScope;

internal sealed class Request
{
    public string open { get; set; }
    public string app { get; set; }
    public string window { get; set; }
    public string dialog { get; set; }
    public string sha256 { get; set; }
    public RegionAnchor[] region { get; set; }
    public int[] rect { get; set; }
    public Step[] steps { get; set; }
    public bool includeMinimized { get; set; }
}

internal sealed class RegionAnchor
{
    public string row { get; set; }
    public string key { get; set; }
    public string name { get; set; }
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
    public int? waitMs { get; set; }
}

internal sealed class Reply
{
    public string host = Environment.MachineName;
    public bool ok;
    public string error;
    public List<object> results = new List<object>();
    internal Desktop.DraftProgress Draft;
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
    [DllImport("kernel32.dll")] static extern SafeProcessHandle OpenProcess(int access, bool inherit, int pid);
    [DllImport("kernel32.dll")] static extern bool ProcessIdToSessionId(int pid, out int session);
    [DllImport("kernel32.dll")] static extern bool GetProcessTimes(SafeProcessHandle process, out long start, out long exit, out long kernel, out long user);
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode)] static extern bool QueryFullProcessImageName(SafeProcessHandle process, int flags, StringBuilder path, ref int size);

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

    // The .NET Framework process snapshot can omit the browser that owns a
    // visible HWND. Verify that owner directly. Keep the same FILETIME token.
    static long OwnerStart(int pid, string image = null, StringBuilder path = null)
    {
        const int QueryLimitedInformation = 0x1000;
        if (pid <= 0) return 0;
        using (var process = OpenProcess(QueryLimitedInformation, false, pid))
        {
            int session;
            if (process.IsInvalid || !ProcessIdToSessionId(pid, out session) || session != SessionId) return 0;
            if (path != null)
            {
                int length = path.Capacity;
                if (!QueryFullProcessImageName(process, 0, path, ref length)) return 0;
                if (image != null && (length <= image.Length ||
                    path[length - image.Length - 1] != '\\' ||
                    !path.ToString(length - image.Length, image.Length).Equals(image, StringComparison.OrdinalIgnoreCase))) return 0;
            }
            long start, exit, kernel, user;
            return GetProcessTimes(process, out start, out exit, out kernel, out user) ? start : 0;
        }
    }

    internal static long RequireOwnerStart(int pid)
    {
        long start = OwnerStart(pid);
        if (start <= 0) throw new InvalidOperationException("Cannot verify window owner.");
        return start;
    }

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
            if (RequireOwnerStart(Owner) != Started) throw new InvalidOperationException("Application restarted.");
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
        string image = app + ".exe";
        var path = new StringBuilder(1024);
        var processes = new Dictionary<int, long>();
        Func<int, bool> matchesApp = pid => {
            long start;
            if (!processes.TryGetValue(pid, out start))
                processes[pid] = start = OwnerStart(pid, image, path);
            return start > 0;
        };
        var matches = new List<Target>();
        EnumWindows((h, arg) => {
            int cloaked;
            if (!IsWindowVisible(h) || (!includeMinimized && IsIconic(h))) return true;
            int owner = Pid(h);
            if (!matchesApp(owner))
            {
                if (!IsAppFrame(h)) return true;
                var hosted = new HashSet<int>();
                EnumChildWindows(h, (child, unused) => {
                    int id = Pid(child);
                    if (matchesApp(id)) hosted.Add(id);
                    return true;
                }, IntPtr.Zero);
                if (hosted.Count != 1) return true;
                owner = hosted.Single();
            }
            if (DwmGetWindowAttribute(h, 14, out cloaked, 4) != 0 || cloaked != 0) return true;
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
            if (String.IsNullOrEmpty(item.Name) && String.IsNullOrEmpty(item.AutomationId) && item.ControlType != ControlType.CheckBox) continue;
            if (skip-- > 0) continue;
            result.Add(new { id = Short(item.AutomationId), name = Short(item.Name),
                type = item.ControlType.ProgrammaticName.Replace("ControlType.", ""),
                enabled = item.IsEnabled, focused = item.HasKeyboardFocus });
            if (result.Count == (step.limit ?? 80)) break;
        }
        return result.ToArray();
    }

    static Condition Selector(int pid, Step step)
    {
        var filter = new List<Condition> { new PropertyCondition(UI.ProcessIdProperty, pid) };
        if (!String.IsNullOrEmpty(step.id)) filter.Add(new PropertyCondition(UI.AutomationIdProperty, step.id));
        if (!String.IsNullOrEmpty(step.name)) filter.Add(new PropertyCondition(UI.NameProperty, step.name));
        if (filter.Count == 1) throw new ArgumentException("Specify a control id or exact name.");
        return new AndCondition(filter.ToArray());
    }

    static UI One(UI root, int pid, Step step)
    {
        var found = root.FindAll(Scope.Descendants, Selector(pid, step));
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

    internal static object ToggleCell(Rows.Cell cell, Step step, Action guard)
    {
        if (cell.Type != "CheckBox" || cell.State != step.expect || (step.expect != "Off" && step.expect != "On") ||
            step.text != (step.expect == "Off" ? "On" : "Off") || cell.Key != step.key || cell.Bounds != cell.Original ||
            (cell.Duplicates != null && cell.Duplicates.Any(c => c.Type == "CheckBox" && !c.Runtime.SequenceEqual(cell.Runtime))))
            throw new InvalidOperationException("Expected one unchanged checkbox with a known On/Off state.");
        var node = cell.Element;
        var toggle = (TogglePattern)node.GetCurrentPattern(TogglePattern.Pattern);
        var changed = new TaskCompletionSource<bool>();
        AutomationPropertyChangedEventHandler notify = (sender, args) => changed.TrySetResult(true);
        Automation.AddAutomationPropertyChangedEventHandler(node, TreeScope.Element, notify, TogglePattern.ToggleStateProperty);
        try
        {
            guard();
            if (toggle.Current.ToggleState.ToString() != step.expect) throw new InvalidOperationException("Checkbox changed.");
            try
            {
                toggle.Toggle();
                if (toggle.Current.ToggleState.ToString() != step.text) changed.Task.Wait(1200);
                guard();
                var actual = toggle.Current.ToggleState.ToString();
                if (actual == step.text) return new { sent = "toggle", verified = true, count = 1, state = actual };
            }
            catch (Exception) { throw new InvalidOperationException("Checkbox outcome unknown. Do not replay."); }
            throw new InvalidOperationException("Checkbox state unconfirmed. Do not replay.");
        }
        finally { Automation.RemoveAutomationPropertyChangedEventHandler(node, notify); }
    }

    static object Execute(Target target, Step step, OpenSky sky, ref Rows snapshot, Rows firstLive = null, Rows previous = null)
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
        if (rowAction)
        {
            // A wait batch can share the just-captured live baseline with its first action.
            bool view = Rows.ViewStep(step);
            var idle = view ? (uint?)RequireIdle(Sample(target,60),InputHeld(),null) : null;
            var rootElement = firstLive == null && !view ? UI.FromHandle(target.Handle) : null;
            var local = previous == null || view ? null : previous.TryBranch(rootElement, target.Owner, target.Token, step);
            var live = view ? Rows.CaptureView(target,true) : firstLive ?? local ?? Rows.Capture(rootElement, target.Owner, target.Token, true);
            var cell = live.Resolve(step);
            if (step.op == "toggle")
            {
                uint last = RequireIdle(Sample(target, 60), InputHeld(), null);
                var before = Vision.Pointer();
                return ToggleCell(cell, step, () => {
                    CheckHit(target, live.Resolve(step), Center(cell), before);
                    RequireIdle(Sample(target, 60), InputHeld(), last);
                });
            }
            bool chromium = (WebId(cell.Runtime,false) || WebId(cell.Runtime,true)) && cell.Element.Current.FrameworkId == "Chrome";
            if (view && !chromium) throw new InvalidOperationException("Renderer identity changed. No action sent.");
            if (local != null || chromium)
            {
                var at = Center(cell);
                var relation = RendererPoint(target.Handle,target.Owner,cell.Runtime,at);
                if (chromium && relation != "renderer_hit" && new IntPtr(cell.Runtime[1]) != target.Handle)
                    throw new InvalidOperationException("Renderer not at target ("+relation+"). Check status.view and viewRows. No action sent.");
                var matched = CheckHit(target,cell,at,Vision.Pointer());
                if (chromium && matched != cell && !matched.Runtime.SequenceEqual(cell.Runtime))
                    throw new InvalidOperationException("Different cell at target. Read fresh rows. No action sent.");
                if (view)
                {
                    live.CheckView(target);
                    if (RendererPoint(target.Handle,target.Owner,cell.Runtime,at) != "renderer_hit")
                        throw new InvalidOperationException("View changed. No action sent.");
                    RequireIdle(Sample(target,60),InputHeld(),idle);
                }
            }
            target.CheckForeground();
            if (InputHeld()) throw new InvalidOperationException("Mouse or keyboard in use.");
            var tick = InputTick();
            if (step.op == "scroll")
                Vision.Scroll(target.Handle, cell.Bounds, sky, step.text);
            else
                cell.Invoke();
            return Sent(target,sky,step.op,tick,step.op == "scroll" ? "OpenSky" : "UIA");
        }
        var root = UI.FromHandle(target.Handle);
        if (step.op == "inspect") return Inspect(root, target.Owner, step);
        UI control = One(root, target.Owner, step);
        var value = step.op == "read" || step.op == "set" || step.op == "type" || step.expect != null ? Read(control) : null;
        if (step.expect != null && value != step.expect)
            throw new InvalidOperationException("Control value changed.");
        if (step.op == "read") return new { value = Short(value), truncated = value != null && value.Length > 180 };
        if (!control.Current.IsEnabled) throw new InvalidOperationException("Control disabled.");
#if LOCAL_DESKTOP
        target.CheckForeground();
        if (InputHeld()) throw new InvalidOperationException("Mouse or keyboard in use.");
#else
        target.Check();
#endif
        if (input)
        {
            var tick = InputTick();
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
            return Sent(target,sky,step.op,tick,"OpenSky");
        }
        switch (step.op)
        {
            case "focus":
                Focus(target, control);
                break;
            case "click":
                var invoke = (InvokePattern)control.GetCurrentPattern(InvokePattern.Pattern);
                var beforeInvoke = InputTick();
                invoke.Invoke();
                return Sent(target,sky,step.op,beforeInvoke,"UIA");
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

    static object Sent(Target target, OpenSky sky, string operation, uint? before, string via)
    {
        var tick = operation == "type" || operation == "press" ? ObserveInput(target,before) : InputTick();
        var observation = new InputObservation(operation,before,tick,
            target == null ? (bool?)null : GetForegroundWindow() == target.Handle);
        if (sky != null) sky.LastInput = observation;
        return new { sent=operation, via, inputObservation=observation.Describe(tick) };
    }

    internal static void ValidateNavigation(Step step)
    {
        bool probe = step.op == "focusInfo";
        if (step.row != null || step.key != null || step.control != null || step.type != null || step.id != null ||
            step.limit != null || step.offset != null || step.minIdleSeconds != null || step.waitMs != null || step.expect != null ||
            !Vision.SafeLabel(step.name) || (probe ? step.text != null || step.snapshot != null :
            step.op != "press" || String.IsNullOrWhiteSpace(step.snapshot) || (step.text != "tab" && step.text != "shift+tab")))
            throw new ArgumentException("Use focusInfo with an exact label, then press alone with the same name, snapshot and tab or shift+tab.");
    }

    // Bind the actual keyboard focus, never the first item with the same name.
    internal sealed class TabStop
    {
        internal int[] Id;
        internal System.Windows.Rect Bounds;
        internal string Role, Label;
        internal IntPtr Renderer, Receiver;
        internal uint Tick;
        internal bool Same(TabStop other)
        {
            return other != null && Renderer == other.Renderer && Receiver == other.Receiver && Label == other.Label &&
                Id.SequenceEqual(other.Id) && Bounds == other.Bounds && Role == other.Role;
        }
        internal double[] Rect { get { return new[] { Bounds.Left,Bounds.Top,Bounds.Width,Bounds.Height }; } }
    }

    internal static TabStop FocusedStop(Target target, UI node, string source, Func<Rows.Cell,UI> point)
    {
        if (node == null || node.Current.ProcessId != target.Owner) throw new Vision.PointException("focus_owner","navigation");
        var info = node.Current;
        if (!Object.Equals(node.GetCurrentPropertyValue(UI.IsPasswordProperty,true),false) || !info.IsEnabled ||
            info.IsOffscreen || !info.HasKeyboardFocus || !info.IsKeyboardFocusable || info.BoundingRectangle.IsEmpty)
            throw new Vision.PointException("focus_unavailable","navigation");
        var id = node.GetRuntimeId();
        var role = info.ControlType;
        if (id == null || id.Length == 0 || (source != null && (role != ControlType.Hyperlink && role != ControlType.Button ||
            info.Name != source || Rows.Sensitive.IsMatch(info.AutomationId ?? ""))))
            throw new Vision.PointException("focus_source_mismatch","navigation");
        var box = info.BoundingRectangle;
        var cell = new Rows.Cell { Element=node,Runtime=id,Name=source,Original=box,Bounds=box };
        var at = Center(cell);
        var h = (WebId(id,false) || WebId(id,true)) ? new IntPtr(id[1]) :
            AccessibleEditor.AncestorRenderer(node,target.Owner,new RendererInfo());
        if (NativeWindowFailure(target.Handle,target.Owner,h) != null || Vision.ChildPoint(target.Handle,h,at) != "self")
            throw new Vision.PointException("focus_renderer_mismatch","navigation");
        if (source != null && MatchHit(target.Owner,cell,point(cell)) != cell)
            throw new Vision.PointException("focus_hit_mismatch","navigation");
        var receiver = WebFocus(target.Handle,target.Owner,h);
        if (!node.Current.HasKeyboardFocus || !node.GetRuntimeId().SequenceEqual(id) || node.Current.BoundingRectangle != box ||
            node.Current.IsPassword || (source != null && node.Current.Name != source))
            throw new Vision.PointException("focus_changed","navigation");
        return new TabStop { Id=id,Role=role.ProgrammaticName.Replace("ControlType.",""),Label=source,Bounds=box,Renderer=h,Receiver=receiver };
    }

    internal static object NavigateOnce(TabStop source, Func<TabStop> checkSource, Action send, Func<TabStop> readAfter)
    {
        if (!source.Same(checkSource()) || !source.Same(checkSource()))
            throw new InvalidOperationException("Focus changed. No navigation sent.");
        try { send(); }
        catch (Exception) { throw new InvalidOperationException("Navigation outcome unknown. Inspect focus. Do not replay."); }
        TabStop after = null;
        try
        {
            var observed = readAfter();
            if (observed.Renderer == source.Renderer && !observed.Id.SequenceEqual(source.Id) && observed.Same(readAfter()))
                after = observed;
        }
        catch (Exception) { /* No output about a protected or unbound destination. */ }
        return new { sent="press", via="OpenSky", count=1, verified=after!=null,
            reason=after==null ? "focus_unconfirmed" : "focus_moved", needsFreshRows=true,
            type=after==null ? null : after.Role, rect=after==null ? null : after.Rect };
    }

    static object Navigate(Target target, Step step, OpenSky sky, Rows previous, out Rows next)
    {
        next = null;
        ValidateNavigation(step);
        bool probe = step.op == "focusInfo";
        if (!probe && previous == null) throw new InvalidOperationException("Check focusInfo on this connection first.");
        var source = probe ? null : previous.TakeFocus(target.Token,step.snapshot);
        uint tick = RequireIdle(Sample(target,60),InputHeld(),probe ? (uint?)null : source.Tick);
        var pointer = Vision.Pointer();
        uint? sentTick = null;
        Func<string,TabStop> read = label => {
            target.CheckForeground();
            var current = FocusedStop(target,UI.FocusedElement,label,c=>PointElement(target,c,pointer));
            if (label != null)
            {
                RequireIdle(Sample(target,60),InputHeld(),tick);
                if (!probe && !previous.Matches(target.Token,step.snapshot))
                    throw new InvalidOperationException("Expired receipt. No navigation sent.");
            }
            else if (!sentTick.HasValue || InputTick()!=sentTick || Unlocked()!=true || InputHeld()) throw new InvalidOperationException();
            target.CheckForeground();
            return current;
        };
        if (probe)
        {
            source = read(step.name);
            if (!source.Same(read(step.name))) throw new InvalidOperationException("Focus changed. No receipt.");
            source.Tick = tick;
            string receipt;
            next = Rows.FocusReceipt(target.Token,source,out receipt);
            return new { readOnly=true,verified=true,snapshot=receipt,type=source.Role,rect=source.Rect };
        }
        sky.Prepare();
        return NavigateOnce(source,()=>read(step.name),()=>{
            sky.Send("press "+step.text,"press");
            sentTick = InputTick();
            sky.LastInput = new InputObservation("press",tick,sentTick);
        },()=>read(null));
    }

    public static void Run(Request request, Reply reply, OpenSky sky, ref Rows snapshot)
    {
        string reuse = request == null || request.steps == null || request.steps.Length == 0 ||
            request.steps[0] == null ? null : request.steps[0].snapshot;
        var previous = snapshot;
        if (reuse == null) snapshot = null;
        Step single = request != null && request.steps != null && request.steps.Length == 1 ? request.steps[0] : null;
        bool pressFocus = single != null && single.op == "press" && single.snapshot != null;
        if (previous != null && !pressFocus) previous.DiscardFocus();
        if (pressFocus) snapshot = null;
        bool file = single != null && (single.op == "fileDialogInfo" || single.op == "fileDialog" || single.op == "fileName" || single.op == "confirmFile");
        if (previous != null && (!file || single.op != "confirmFile")) previous.DiscardFile();
        if (previous != null && (single == null || single.op != "continueDraft")) previous.DiscardPrefix();
        bool imageInfo = single != null && single.op == "imageInfo";
        bool clickImage = single != null && single.op == "clickImage";
        if (previous != null && !clickImage && (single == null || single.op != "clickRegionText")) previous.DiscardRegion();
        if (clickImage || (single != null && single.op == "clickRegionText")) snapshot = null;
        bool crop = single != null && (single.op == "crop" || single.op == "cropInfo" || single.op == "cropVisible" || single.op == "preview");
        if (request != null && request.rect != null && !crop && !imageInfo)
            throw new ArgumentException("Use rect with imageInfo, cropInfo, crop or cropVisible alone.");
        if (request != null && request.region != null && !imageInfo && (single == null ||
            (single.op != "regionText" && single.op != "waitNotice" && !(single.op == "confirmFile" && single.text != null))))
            throw new ArgumentException("Use region only for imageInfo, regionText or a filtered notice watch.");
        if (request != null && request.sha256 != null && !file) throw new ArgumentException("Use sha256 with fileName or fileDialog only.");
        if (single != null && single.op == "verifyFile" && request.app == null && request.window == null &&
            request.open == null && request.dialog == null && !request.includeMinimized)
        {
            snapshot = null;
            reply.results.Add(VerifyTransfer(single));
            return;
        }
        if (request != null && request.dialog != null && !file)
            throw new ArgumentException("Use dialog only for an owned file picker.");
        if (request != null && request.open != null)
        {
            if (request.app != null || request.window != null || request.steps != null || request.includeMinimized)
                throw new ArgumentException("Specify open alone.");
#if !LOCAL_DESKTOP
            if (request.open == InstalledApp)
            {
                reply.results.Add(OpenInstalled());
                return;
            }
#endif
            if (!new[] { "calculator", "notepad", "files", "settings", "edge", "word", "excel", "vscode" }.Contains(request.open))
                throw new ArgumentException("Choose one supported application to open.");
            CheckDesktop();
            sky.Prepare();
            CheckDesktop();
#if LOCAL_DESKTOP
            if (InputHeld()) throw new InvalidOperationException("Mouse or keyboard in use.");
#endif
            sky.Send("open " + request.open, "open");
            reply.results.Add(new { sent = "open", app = request.open, via = "OpenSky" });
            return;
        }
        if (request == null || String.IsNullOrWhiteSpace(request.app) || request.app.Length > 100)
            throw new ArgumentException("An exact process name without .exe is required.");
        if (request.includeMinimized && (request.window != null || request.steps != null))
            throw new ArgumentException("Use includeMinimized for window discovery only.");
        if (request.steps != null && request.steps.Length == 1 && request.steps[0] != null &&
            (request.steps[0].op == "status" || request.steps[0].op == "activate" || request.steps[0].op == "maximize"))
        {
            snapshot = null;
            reply.results.Add(WindowOperation(request.app, request.window, request.steps[0],sky == null ? null : sky.LastInput));
            return;
        }
        CheckDesktop();
        // Crop requests already carry a selection. Do not open other processes
        // to rediscover it, especially when reporting an unrelated overlay.
        if (crop || imageInfo || clickImage)
        {
            snapshot = null;
            var handle = GetForegroundWindow();
            var pid = Pid(handle);
            var prefix = handle.ToInt64() + "-" + pid + "-";
            if (handle == IntPtr.Zero || pid <= 0 || request.window == null || !request.window.StartsWith(prefix, StringComparison.Ordinal))
                throw new Vision.PointException("not_foreground", "crop_start");
            var front = new Target { Handle = handle, Owner = pid,
                Started = OwnerStart(pid, request.app + ".exe", new StringBuilder(1024)) };
            if (front.Started <= 0 || front.Token != request.window)
                throw new Vision.PointException("owner_mismatch", "crop_start");
            if (crop) reply.results.Add(Crop(front, single, request.rect));
            else reply.results.Add(ImageOperation(front, single, request, previous, out snapshot));
            return;
        }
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
        if (single != null && (single.op == "focusInfo" || pressFocus))
        {
            reply.results.Add(Navigate(selected,single,sky,previous,out snapshot));
            return;
        }
        if (single != null && (single.op == "viewRows" || single.op == "observeRows"))
        {
            snapshot = null;
            bool observe = single.op == "observeRows";
            if (single.name != null || single.id != null || single.row != null || single.key != null || single.type != null ||
                single.snapshot != null || single.control != null || single.minIdleSeconds != null ||
                single.waitMs < 0 || single.waitMs > Rows.MaxWaitMs || single.limit < 1 || single.limit > 200 ||
                (single.expect != null && (String.IsNullOrWhiteSpace(single.expect) || single.expect.Length > 180 ||
                    single.expect.Any(Char.IsControl) || Rows.Sensitive.IsMatch(single.expect))) ||
                (observe && (single.expect == null || single.offset != null || single.limit != null ||
                    String.IsNullOrWhiteSpace(single.text) || single.text.Length > 180 || single.text.Any(Char.IsControl) ||
                    Rows.Sensitive.IsMatch(single.text))))
                throw new ArgumentException(observe ? "Use observeRows alone with exact page label expect, text filter and optional waitMs (0-10000)." :
                    "Use viewRows alone with optional text, offset, limit (1-200), exact safe expect and waitMs (0-10000).");
            if (observe)
            {
                var start = Sample(selected,60);
                bool first = true;
                reply.results.Add(Rows.ReadView(selected,single,()=>{
                    CheckObservation(first ? start : Sample(selected,60),start);
                    first=false;
                },start.foreground));
                return;
            }
            selected.CheckForeground();
            if (Unlocked() != true) throw new InvalidOperationException("Unlocked foreground required.");
            uint? tick = null;
            var page = Rows.ReadView(selected,single,()=>{
                if (!(single.waitMs > 0) && single.expect == null) return;
                var state = Sample(selected,60);
                string stop = CropState(state,tick,state.inputHeld == true);
                if (stop != null) throw new Vision.PointException(stop,"view");
                tick = state.last;
            });
            selected.CheckForeground();
            if (Unlocked() != true) throw new InvalidOperationException("Unlocked foreground required.");
            reply.results.Add(page);
            return;
        }
        bool prefixStep = single != null && (single.op == "draftPrefix" || single.op == "continueDraft");
        if (!prefixStep && request.steps.Any(Rows.ViewStep) && (single == null || (single.op != "hitInfo" && single.op != "click") ||
            String.IsNullOrWhiteSpace(single.key) || String.IsNullOrWhiteSpace(single.name) || single.name.Length > 180 ||
            Rows.Sensitive.IsMatch(single.name) || single.control != null || single.text != null || single.expect != null))
            throw new ArgumentException("Use one viewRows row with hitInfo, click, draftPrefix or continueDraft.");
        if (Rows.ViewStep(single) && Unlocked() != true) throw new InvalidOperationException("Unlocked foreground required.");
        if (file)
        {
            snapshot = null;
            var candidate = targets.SingleOrDefault(t => request.dialog == null ? t.Handle == GetForegroundWindow() : t.Token == request.dialog);
            reply.results.Add(FileOperation(selected, candidate, request.dialog, single, previous, out snapshot, request.sha256, request.region));
            return;
        }
        if (single != null && single.op == "fileRows")
        {
            snapshot = null;
            selected.CheckForeground();
            var result = Rows.FileRows(UI.FromHandle(selected.Handle), selected.Owner, single);
            selected.CheckForeground();
            reply.results.Add(result);
            return;
        }
        if (single != null && (single.op == "regionText" || single.op == "clickRegionText"))
        {
            snapshot = null;
            reply.results.Add(RegionOperation(selected, single, request.region, previous, sky, out snapshot));
            return;
        }
        if (single != null && single.op == "waitNotice")
        {
            if (single.row != null || single.key != null || single.snapshot != null || single.type != null || single.id != null ||
                single.name != null || single.limit != null || single.offset != null || single.control != null || single.expect != null ||
                single.minIdleSeconds != null || single.waitMs < 100 || single.waitMs > 8000)
                throw new ArgumentException("Use waitNotice alone with text and optional waitMs (100-8000).");
            selected.CheckForeground();
            using (var notice = WatchNotices(selected, single.text, request.region))
            {
                notice.Start();
                var notices = notice.Wait(single.waitMs ?? 2500);
                selected.CheckForeground();
                reply.results.Add(new { notice = notices.Select(n => n.text).FirstOrDefault(), notices, observed = notices.Length != 0,
                    frames = notice.Frames, readOnly = true });
            }
            return;
        }
        if (request.steps.Length == 1 && request.steps[0] != null &&
            (request.steps[0].op == "hover" || request.steps[0].op == "clickMenu"))
        {
            snapshot = null; // A menu receipt is consumed even when validation fails.
            reply.results.Add(MenuOperation(selected, request.steps[0], previous, out snapshot));
            return;
        }
        if (previous != null) previous.DiscardMenu();
        if (request.steps.Any(s => s != null && s.op == "refreshRows"))
        {
            snapshot = null;
            Rows.ValidateRefresh(request.steps);
            selected.CheckForeground();
            var result = Rows.Refresh(UI.FromHandle(selected.Handle), selected.Owner, selected.Handle,
                selected.Token, request.steps, ref previous);
            selected.CheckForeground();
            snapshot = previous;
            reply.results.Add(result);
            return;
        }
        if (request.steps.All(s => s != null && (s.op == "editorInfo" || s.op == "hitInfo")))
        {
            InspectPoints(selected, request.steps, previous, reply);
            snapshot = previous;
            return;
        }
        if (prefixStep)
        {
            snapshot = null;
            reply.results.Add(DraftPrefix(selected, single, previous, reply, out snapshot));
            return;
        }
        if (single != null && (single.op == "draft" || single.op == "focusDraft"))
        {
            snapshot = null;
            ValidateDraft(single);
            reply.Draft = new DraftProgress();
            reply.results.Add(WriteDraft(selected, single, previous, reply.Draft));
            return;
        }
        var last = request.steps.Last();
#if LOCAL_DESKTOP
        if (last != null && last.op == "waitFor")
        {
            snapshot = null;
            VerifiedClick(selected, request.steps, reply);
            return;
        }
#endif
        bool watch = last != null && last.op == "waitChanges";
        for (int i = 0; i < request.steps.Length; i++)
        {
            var step = request.steps[i];
            if (step == null) throw new ArgumentException("Missing step.");
            if (step.op == "waitChanges")
            {
                if (i != request.steps.Length - 1 || (step.snapshot != null && i != 0) || reuse != step.snapshot ||
                    step.waitMs < 0 || step.waitMs > Rows.MaxWaitMs || step.limit < 1 || step.limit > 200 ||
                    step.offset != null || step.row != null || step.key != null || step.type != null || step.id != null ||
                    step.name != null || step.control != null || step.minIdleSeconds != null ||
                    (step.expect != null && String.IsNullOrWhiteSpace(step.expect)))
                    throw new ArgumentException("Use waitChanges last with waitMs (0-10000), text, expect or limit. Use a snapshot only when alone.");
                continue;
            }
            if (step.waitMs != null) throw new ArgumentException("Use waitMs with waitChanges only.");
            if (step.minIdleSeconds != null || step.op == "status" || step.op == "activate" || step.op == "maximize")
                throw new ArgumentException("Use status, activate or maximize alone with an optional minIdleSeconds.");
            if (step.control != null && (step.op != "click" || String.IsNullOrWhiteSpace(step.name) ||
                step.id != null || step.row != null || step.expect != null || step.text != null))
                throw new ArgumentException("Use control only with click and the exact button name.");
            if (step.op == "crop" || step.op == "cropInfo" || step.op == "cropVisible" || step.op == "preview")
                throw new ArgumentException("Use preview, cropInfo, crop or cropVisible alone.");
            if (step.snapshot != reuse || (reuse != null && step.op != "rows"))
                throw new ArgumentException("Use one snapshot only with read-only rows steps.");
            if (step.limit < 1 || step.limit > 200 || (step.op == "inspect" && step.offset < 0) ||
                ((step.offset.HasValue || step.limit.HasValue) && step.op != "rows" && step.op != "inspect"))
                throw new ArgumentException("Use offset and limit (1-200) with rows or inspect.");
            if (step.row != null || step.key != null || step.type != null)
            {
                if (String.IsNullOrEmpty(step.row) || step.id != null ||
                    (String.IsNullOrEmpty(step.name) && String.IsNullOrEmpty(step.key)) ||
                    (step.op != "read" && step.op != "click" && step.op != "scroll" && step.op != "toggle"))
                    throw new ArgumentException("Use row with a cell key or name for read, click, toggle or scroll.");
                if (step.op == "toggle" && (single == null || String.IsNullOrEmpty(step.key) || step.type != "CheckBox" ||
                    step.name != null || !((step.expect == "Off" && step.text == "On") || (step.expect == "On" && step.text == "Off"))))
                    throw new ArgumentException("Toggle a single CheckBox by row/key with explicit expect and desired On/Off text.");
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
        if (request.steps.Length == 1 && last.op == "read" && last.row != null && previous != null)
        {
            selected.Check();
            var result = previous.TryRead(UI.FromHandle(selected.Handle), selected.Owner, selected.Token, last);
            if (result != null)
            {
                selected.Check();
                snapshot = previous; // Keep the original page and expiry, never patch it with a partial tree.
                reply.results.Add(result);
                return;
            }
        }
        if (!watch)
        {
            foreach (var step in request.steps)
                reply.results.Add(Execute(selected, step, sky, ref snapshot, previous: single == null ? null : previous));
            return;
        }

        selected.Check();
        var root = UI.FromHandle(selected.Handle);
        using (var changes = new Rows.Watch(root, last.waitMs ?? Rows.DefaultWaitMs))
        {
            // Subscribe before the first action so a synchronous update cannot get lost.
            var first = request.steps[0];
            bool live = first.row != null && first.op != "read";
            if (live) selected.CheckForeground();
            var before = reuse != null ? snapshot : Rows.Capture(root, selected.Owner, selected.Token, live);
            selected.Check();
            snapshot = live ? null : before;
            for (int i = 0; i < request.steps.Length - 1; i++)
                reply.results.Add(Execute(selected, request.steps[i], sky, ref snapshot, live && i == 0 ? before : null));
#if LOCAL_DESKTOP
            reply.results.Add(changes.Compare(selected, before, last, out snapshot, true));
            if (!changes.Verified)
                throw new InvalidOperationException("Expected change not verified. Check the window before continuing. Do not replay.");
#else
            reply.results.Add(changes.Compare(selected, before, last, out snapshot));
#endif
        }
    }
}
