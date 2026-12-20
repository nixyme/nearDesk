using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text.RegularExpressions;
using System.Threading.Tasks;
using System.Windows;
using System.Windows.Automation;
using UI = System.Windows.Automation.AutomationElement;

// A short-lived, screen-ordered view of this window only. A key is the path of
// child indices in the UIA control view. It is never sufficient to act by itself.
internal sealed partial class Rows
{
    internal sealed class Cell
    {
        internal UI Element;
        internal Cell[] Duplicates;
        internal Tuple<int[], Rect> Icon;
        internal int[] Runtime;
        internal Rect Original, Bounds;
        internal string Key, Name, Type, State;
        internal bool Enabled, Invokable, Protected, ValueProxy;
        internal int? FileIndex;
        internal int Document;
        internal double Center { get { return Bounds.Top + Bounds.Height / 2; } }

        internal object Describe()
        {
            int document = Duplicates != null && Duplicates.Any(d => d.Document != Document) ? -1 : Document;
            if (Type == "CheckBox") return new { key = Key, name = Desktop.Short(Name), type = Type,
                rect = new[] { Bounds.Left, Bounds.Top, Bounds.Width, Bounds.Height },
                enabled = Enabled, invoke = false, state = State, document };
            return new { key = Key, name = Desktop.Short(Name), type = Type,
                rect = new[] { Bounds.Left, Bounds.Top, Bounds.Width, Bounds.Height },
                enabled = Enabled, invoke = Invokable, document };
        }

        internal object Read(string scope = "window")
        {
            if (Type == "CheckBox") return new { value = State, state = State, scope };
            return new { value = Desktop.Short(Name), truncated = Name.Length > 180, scope };
        }

        internal void Invoke()
        {
            object pattern;
            if (Type == "CheckBox" || !Invokable || !Element.TryGetCurrentPattern(InvokePattern.Pattern, out pattern))
                throw new InvalidOperationException("This cell has no UIA Invoke action.");
            ((InvokePattern)pattern).Invoke();
        }
    }

    sealed class Line
    {
        internal string Token, Branch;
        internal Cell[] Cells, Members;
    }

    // Do not request Value, TextPattern, help text, or the contents of editable fields.
    // Hide the entire visual line when a credential label has a separate value cell.
    const string CredentialPattern =
        @"password|passwd|passphrase|passcode|secret|credential|token|bearer\b|api[ _-]?key|private[ _-]?key|" +
        @"\b(otp|totp|pin|authorization|verification code|recovery code|access key)\b|密码|密钥|口令|验证码|凭证|令牌|助记词|" +
        @"://[^ /]+@|[?&][^=&\s]+=|[a-z0-9_-]{10,}\.[a-z0-9_-]{10,}\.";
    internal static readonly Regex Sensitive = new Regex(CredentialPattern + @"|[a-z0-9_+/=-]{32,}",
        RegexOptions.IgnoreCase | RegexOptions.CultureInvariant, TimeSpan.FromMilliseconds(50));
    readonly List<Line> lines = new List<Line>();
    // Page-local references, never a tab selector or authority to send input.
    // A document's title, focus flag and RuntimeId are deliberately not exported.
    sealed class DocumentHint
    {
        public int index;
        public double[] rect;
        public string center;
    }
    readonly List<DocumentHint> documents = new List<DocumentHint>();
    bool moreDocuments;
    // A window tree is only an observation. Never promote a center hit,
    // selected TabItem, or cached hint to a verified document binding.
    string DocumentState
    {
        get
        {
            if (moreDocuments) return "truncated";
            if (documents.Count == 0) return "none";
            if (documents.All(d=>d.center=="hidden")) return "hidden_only";
            int hits = documents.Count(d=>d.center=="renderer_hit");
            return hits == 0 ? "unconfirmed" : hits == 1 ? "center_hit" : "multiple_hits";
        }
    }
    IntPtr documentWindow;
    // Retain identities, never a provider tree or its cached (possibly private) properties.
    sealed class Branch
    {
        internal int[] Id;
        internal int Handle, Children;
    }
    readonly Dictionary<string, Branch> branches = new Dictionary<string, Branch>();
    readonly string window;
    readonly string snapshot = Guid.NewGuid().ToString("N");
    readonly Stopwatch age = new Stopwatch();
    Vision.Frame frame;
    Desktop.RendererView view;
    bool observing;
    Desktop.TabStop tab;
    internal void DiscardFocus() { tab = null; }

    internal static Rows FocusReceipt(string target, Desktop.TabStop stop, out string id)
    {
        var receipt = new Rows(target) { tab=stop };
        id = receipt.snapshot;
        receipt.age.Start();
        return receipt;
    }

    internal Desktop.TabStop TakeFocus(string target, string id)
    {
        var value = tab;
        tab = null;
        if (value == null || !Matches(target,id)) throw new InvalidOperationException("Focus receipt expired or spent. Check focusInfo again.");
        return value;
    }

    internal Vision.Frame FrameFor(string target) { return Matches(target, snapshot) ? frame : null; }

    Rows(string window) { this.window = window; }

    internal bool Matches(string target, string id)
    {
        return target == window && id == snapshot && age.ElapsedMilliseconds < 50000;
    }

    [DllImport("user32.dll")] static extern int GetSystemMetrics(int index);
    [DllImport("user32.dll")] static extern IntPtr GetParent(IntPtr window);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr window, out int pid);

    static CacheRequest Properties(bool live, bool fileView = false)
    {
        // One provider traversal. Do not query Current on every descendant of an Electron window.
        var cache = new CacheRequest { TreeScope = TreeScope.Subtree, TreeFilter = Automation.ControlViewCondition,
            AutomationElementMode = live ? AutomationElementMode.Full : AutomationElementMode.None };
        foreach (var p in new[] { UI.NameProperty, UI.ControlTypeProperty, UI.ProcessIdProperty,
            UI.IsPasswordProperty, UI.IsOffscreenProperty, UI.BoundingRectangleProperty }) cache.Add(p);
        if (fileView)
        {
            // inspect sees raw descendants that a legacy accessibility proxy may
            // omit from ControlView. Never ask for the value of an editor.
            cache.TreeFilter = Automation.RawViewCondition;
            cache.Add(UI.IsValuePatternAvailableProperty);
            cache.Add(UI.IsTextPatternAvailableProperty);
            cache.Add(UI.IsKeyboardFocusableProperty);
            cache.Add(ValuePattern.IsReadOnlyProperty);
            cache.Add(GridItemPattern.RowProperty);
            cache.Add(GridItemPattern.RowSpanProperty);
        }
        else foreach (var p in new[] { UI.IsEnabledProperty, UI.IsInvokePatternAvailableProperty,
            TogglePattern.ToggleStateProperty }) cache.Add(p);
        return cache;
    }

    static Rect Viewport(UI tree)
    {
        var screen = new Rect(GetSystemMetrics(76), GetSystemMetrics(77), GetSystemMetrics(78), GetSystemMetrics(79));
        return Rect.Intersect(screen, tree.Cached.BoundingRectangle);
    }

    internal static Rows Capture(UI root, int pid, string window, bool live = false, bool menuView = false, bool imageView = false)
    {
        var cache = Properties(live);
        if (!live) cache.Add(UI.NativeWindowHandleProperty);
        if (imageView)
        {
            cache.Add(UI.IsKeyboardFocusableProperty);
            cache.Add(UI.IsValuePatternAvailableProperty);
        }
        var tree = root.GetUpdatedCache(cache);
        var result = new Rows(window);
        if (!live && tree.Cached.NativeWindowHandle != 0)
        {
            result.documentWindow = new IntPtr(tree.Cached.NativeWindowHandle);
            result.frame = Vision.Geometry(result.documentWindow);
        }
        if (imageView) result.excluded = new List<Rect>();
        var cells = new List<Cell>();
        result.Visit(tree, pid, Viewport(tree), "", cells, live, !live);
        result.Group(cells, menuView);
        result.age.Start();
        return result;
    }

    // FindAll(Children) can skip Chromium's Document fragment root. Get its
    // identity without reading names, values, or the body of a loading page.
    internal static UI DocumentHeader(IntPtr renderer, int pid, out int[] id)
    {
        var cache = new CacheRequest { TreeScope=TreeScope.Element | TreeScope.Children, TreeFilter=Automation.ControlViewCondition };
        foreach (var property in new[] { UI.ControlTypeProperty, UI.FrameworkIdProperty, UI.NativeWindowHandleProperty,
            UI.IsPasswordProperty, UI.IsOffscreenProperty, UI.IsEnabledProperty, UI.ProcessIdProperty, UI.BoundingRectangleProperty })
            cache.Add(property);
        return RendererDocument(UI.FromHandle(renderer).GetUpdatedCache(cache),renderer,pid,out id);
    }

    static UI RendererDocument(UI tree, IntPtr renderer, int pid, out int[] id)
    {
        var top = tree.Cached;
        var children = tree.CachedChildren;
        string issue = new IntPtr(top.NativeWindowHandle) != renderer || top.ProcessId != pid ? "owner_mismatch" :
            top.IsPassword || top.IsOffscreen ? "unavailable" : top.ControlType != ControlType.Pane ? "not_pane" :
            children == null || children.Count == 0 ? "no_children" : children.Count > 1 ? "multiple_children" : null;
        if (issue != null) throw new Vision.PointException("renderer_provider_mismatch","view",issue);
        var doc = children[0];
        var info = doc.Cached;
        id = (int[])doc.GetCachedPropertyValue(UI.RuntimeIdProperty);
        if (info.ControlType != ControlType.Document || info.FrameworkId != "Chrome" || info.ProcessId != pid ||
            info.IsPassword || info.IsOffscreen || !info.IsEnabled || !Desktop.WebId(id,false) || new IntPtr(id[1]) != renderer)
            throw new Vision.PointException("document_unverified","view");
        return doc;
    }

    static bool AwaitView(string reason)
    {
        return reason == "renderer_hidden" || reason == "no_renderer" || reason == "renderer_provider_unavailable" ||
            reason == "renderer_provider_mismatch" || reason == "document_unverified";
    }

    // Only an explicit read can wait for a new renderer. Never retain a tree
    // across events, bind an action, or ask a hidden renderer for its document.
    internal static object ReadView(Desktop.Target target, Step step, Action guard, bool? foreground = null)
    {
        var frame = Vision.Geometry(target.Handle);
        int wait = step.waitMs ?? 0;
        bool observe = step.op == "observeRows";
        bool recovery = observe || wait > 0 || step.expect != null;
        string reason = null, providerIssue = null;
        int[] expected = null;
        Desktop.RendererView current = null;
        Func<bool> ready = () => {
            guard();
            if (frame.client == null || frame.dpi == 0) throw new Vision.PointException("geometry_unavailable","view");
            if (Vision.Geometry(target.Handle).Diff(frame) != "stable") throw new Vision.PointException("display_changed","view");
            current = Desktop.CurrentView(target,frame.ClientRect);
            reason = current.Handle == IntPtr.Zero ? current.reason : null;
            providerIssue = null;
            if (reason == null && recovery)
            {
                try { DocumentHeader(current.Handle,target.Owner,out expected); }
                catch (Vision.PointException e) { reason = e.Reason; providerIssue = e.ProviderIssue; }
                catch (ElementNotAvailableException) { reason = "renderer_provider_unavailable"; }
                catch (COMException) { reason = "renderer_provider_unavailable"; }
            }
            return reason == null || !AwaitView(reason);
        };
        try
        {
            if (!ready() && wait > 0)
            {
                using (var watch = new Watch(UI.FromHandle(target.Handle),wait,true)) watch.Until(ready);
                if (!observe) guard();
            }
            if (reason != null) throw new Vision.PointException(reason,"view",providerIssue);
            if (observe) guard();
            var covers = recovery ? new List<Vision.Obstruction>() : null;
            if (recovery && Vision.Cover(target.Handle,current.Area,covers) != null)
                throw new Vision.PointException("coverage_unknown","view");
            var page = CaptureView(target,false,frame,current,expected,observe);
            if (recovery && Vision.Cover(target.Handle,current.Area,covers) != null)
                throw new Vision.PointException("coverage_unknown","view");
            var result = observe ? page.Observation(step,covers,foreground) : page.Page(step,covers);
            guard();
            return result;
        }
        catch (Vision.PointException e) { reason = e.Reason; providerIssue = e.ProviderIssue; }
        catch (ElementNotAvailableException) { reason = "renderer_provider_unavailable"; }
        catch (COMException) { reason = "renderer_provider_unavailable"; }
        string sessionDisplay = reason == "renderer_hidden" || reason == "no_renderer" ? Desktop.SessionDisplay() : null;
        string next = reason == "covered" || reason == "center_other_top" ? "wait_for_uncovered" :
            sessionDisplay == "off" ? "wait_for_display" : reason == "renderer_hidden" || reason == "no_renderer" ?
            "wait_for_renderer" : AwaitView(reason) || reason == "document_empty" ? "wait_for_document" : "check_status_and_page";
        return new { readOnly=true,scope="renderer",verified=false,reason,providerIssue,sessionDisplay,nextCheck=next,
            needsFreshRows=true,rows=new object[0] };
    }

    // Read the provider of the actual hit HWND, never a Document selected by
    // position, focus or title from the browser's combined accessibility tree.
    internal static Rows CaptureView(Desktop.Target target, bool live)
    {
        var frame = Vision.Geometry(target.Handle);
        if (frame.client == null || frame.dpi == 0) throw new Vision.PointException("geometry_unavailable","view");
        var view = Desktop.CurrentView(target,frame.ClientRect);
        if (view.Handle == IntPtr.Zero) throw new Vision.PointException(view.reason,"view");
        return CaptureView(target,live,frame,view,null);
    }

    static Rows CaptureView(Desktop.Target target, bool live, Vision.Frame frame, Desktop.RendererView view, int[] expected,
        bool observe = false)
    {
        var cache = Properties(live);
        if (observe)
        {
            cache.Add(UI.IsKeyboardFocusableProperty);
            cache.Add(UI.IsValuePatternAvailableProperty);
            cache.Add(UI.IsTextPatternAvailableProperty);
        }
        cache.Add(UI.NativeWindowHandleProperty);
        cache.Add(UI.FrameworkIdProperty);
        UI tree;
        try { tree = UI.FromHandle(view.Handle).GetUpdatedCache(cache); }
        catch (Exception) { throw new Vision.PointException("renderer_provider_unavailable","view"); }
        int[] id;
        var doc = RendererDocument(tree,view.Handle,target.Owner,out id);
        if (expected != null && !expected.SequenceEqual(id)) throw new Vision.PointException("document_changed","view");
        var center = new Point(frame.client[0]+frame.client[2]/2,frame.client[1]+frame.client[3]/2);
        if (!doc.Cached.BoundingRectangle.Contains(center))
            throw new Vision.PointException("document_unverified","view");
        var page = new Rows(target.Token+"|view|"+String.Join(",",id)) {
            view=view,frame=frame,documentWindow=target.Handle,observing=observe };
        var viewport = Rect.Intersect(Viewport(tree),new Rect(view.Area.X,view.Area.Y,view.Area.Width,view.Area.Height));
        var cells = new List<Cell>();
        page.Visit(doc,target.Owner,viewport,"",cells,live,false,document:1);
        page.Group(cells);
        page.CheckView(target);
        if (!live)
        {
            // A navigation can replace the document without replacing the HWND.
            int[] after;
            var latest = DocumentHeader(view.Handle,target.Owner,out after);
            if (!id.SequenceEqual(after) || doc.Cached.BoundingRectangle != latest.Cached.BoundingRectangle)
                throw new Vision.PointException("document_changed","view");
            page.CheckView(target);
        }
        return page;
    }

    internal void CheckView(Desktop.Target target)
    {
        if (view == null) return;
        var now = Vision.Geometry(target.Handle);
        if (now.Diff(frame) != "stable") throw new Vision.PointException("display_changed","view");
        var current = Desktop.CurrentView(target,now.ClientRect);
        if (current.Handle != view.Handle || current.Area != view.Area)
            throw new Vision.PointException("renderer_changed","view");
    }

    internal static bool ViewStep(Step step)
    {
        return step != null && step.row != null && step.row.StartsWith("v.",StringComparison.Ordinal);
    }

    void Visit(UI node, int pid, Rect viewport, string path, List<Cell> cells, bool live, bool index,
        FileScan files = null, string fileGroup = "", bool proxy = false, string table = null, int document = 0)
    {
        var info = node.Cached;
        if (view != null && path.Length != 0)
        {
            var runtime = (int[])node.GetCachedPropertyValue(UI.RuntimeIdProperty);
            if (info.ProcessId != pid || info.ControlType == ControlType.Document ||
                !(Desktop.WebId(runtime,true) || Desktop.WebId(runtime,false)) || new IntPtr(runtime[1]) != view.Handle)
                throw new Vision.PointException("mixed_documents","view");
        }
        if (index && info.ControlType == ControlType.Document)
        {
            document = 0;
            var r = info.BoundingRectangle;
            if (info.ProcessId == pid && !info.IsPassword && !info.IsOffscreen && !r.IsEmpty &&
                r.Width >= 2 && r.Height >= 2 && viewport.IntersectsWith(r))
            {
                if (documents.Count == 64) moreDocuments = true;
                else
                {
                    var center = new System.Drawing.Point((int)Math.Floor(r.Left+r.Width/2),(int)Math.Floor(r.Top+r.Height/2));
                    var id = (int[])node.GetCachedPropertyValue(UI.RuntimeIdProperty);
                    document = documents.Count + 1;
                    documents.Add(new DocumentHint { index = document, rect = new[] { r.Left, r.Top, r.Width, r.Height },
                        center = Desktop.RendererPoint(documentWindow,pid,id,center) });
                }
            }
        }
        if (files != null)
        {
            var type = info.ControlType;
            if (info.ProcessId != pid || type == ControlType.ListItem || type == ControlType.List ||
                type == ControlType.Document || type == ControlType.Pane)
            { table = null; fileGroup = path; }
            else if (type == ControlType.Table || type == ControlType.DataGrid) table = fileGroup = path;
            else if (type == ControlType.DataItem)
            {
                fileGroup = path;
                if (table != null)
                {
                    var row = node.GetCachedPropertyValue(GridItemPattern.RowProperty, true);
                    if (row is int && (int)row >= 0 && Object.Equals(node.GetCachedPropertyValue(GridItemPattern.RowSpanProperty, true), 1))
                        files.GridRows[path] = table + ":" + (int)row;
                }
            }
        }
        if (excluded != null && !info.IsOffscreen && path.Length != 0 &&
            (info.IsPassword || info.ControlType == ControlType.Edit || info.ControlType == ControlType.ComboBox ||
            ((info.ControlType == ControlType.Custom || info.ControlType == ControlType.Group) &&
                ((bool)node.GetCachedPropertyValue(UI.IsValuePatternAvailableProperty) || info.IsKeyboardFocusable)) ||
            (info.Name != null && Sensitive.IsMatch(info.Name)))) excluded.Add(info.BoundingRectangle);
        if (info.ProcessId == pid && path.Length != 0)
        {
            bool hide = info.IsPassword || info.ControlType == ControlType.Edit;
            bool wrapper = info.ControlType == ControlType.Custom || info.ControlType == ControlType.Group;
            if (observing && (hide || info.ControlType == ControlType.ComboBox || (wrapper &&
                ((bool)node.GetCachedPropertyValue(UI.IsValuePatternAvailableProperty) ||
                (info.IsKeyboardFocusable && (bool)node.GetCachedPropertyValue(UI.IsTextPatternAvailableProperty))))))
            {
                // Do not issue a background observation for editable fields or
                // their descendants. Protect adjacent cells on the same band.
                var blocked = Rect.Intersect(viewport,info.BoundingRectangle);
                if (!info.IsOffscreen && !blocked.IsEmpty) cells.Add(new Cell { Bounds=blocked, Protected=true });
                return;
            }
            if (files != null)
            {
                hide |= info.ControlType == ControlType.ComboBox;
                if (wrapper && info.IsKeyboardFocusable && (bool)node.GetCachedPropertyValue(UI.IsTextPatternAvailableProperty))
                    hide = true;
                if (wrapper && (bool)node.GetCachedPropertyValue(UI.IsValuePatternAvailableProperty))
                {
                    bool readOnly = Object.Equals(node.GetCachedPropertyValue(ValuePattern.IsReadOnlyProperty, true), true);
                    if (info.IsKeyboardFocusable && !readOnly) hide = true;
                    // A non-focusable value proxy may be a static table cell or
                    // an editor. Require independent evidence outside it below.
                    if (!readOnly) proxy = true;
                }
            }
            var box = Rect.Intersect(viewport, info.BoundingRectangle);
            if (!info.IsOffscreen && !box.IsEmpty && box.Width >= 1 && box.Height >= 1)
            {
                string name = hide ? "" : info.Name;
                bool check = info.ControlType == ControlType.CheckBox;
                if (files != null)
                    AddFileCell(files, cells, fileGroup, box, name, info.ControlType, hide, proxy,
                        wrapper, node.CachedChildren != null && node.CachedChildren.Count != 0, path);
                else if (info.IsPassword || check || !String.IsNullOrWhiteSpace(name))
                {
                    if (name == null) name = "";
                    var state = check ? node.GetCachedPropertyValue(TogglePattern.ToggleStateProperty, true) : null;
                    bool sensitive = info.IsPassword || name.Length > 4096 || Sensitive.IsMatch(name);
                    cells.Add(new Cell { Element = live ? node : null, Key = path, Original = info.BoundingRectangle, Document = document,
                        Bounds = box, Name = sensitive ? "" : name, Protected = sensitive,
                        Icon = !live && !observing && !sensitive && info.ControlType == ControlType.Hyperlink ? LinkIcon(node, pid) : null,
                        Enabled = info.IsEnabled, Type = info.ControlType.ProgrammaticName.Replace("ControlType.", ""),
                        State = !check ? null : state is ToggleState ? state.ToString() : "Unknown",
                        Invokable = (bool)node.GetCachedPropertyValue(UI.IsInvokePatternAvailableProperty),
                        Runtime = (int[])node.GetCachedPropertyValue(UI.RuntimeIdProperty) });
                }
            }
            if (hide) return;
        }
        var children = node.CachedChildren;
        if (children == null || children.Count == 0) return;
        if (index) branches[path] = new Branch { Id = (int[])node.GetCachedPropertyValue(UI.RuntimeIdProperty),
            Handle = info.NativeWindowHandle, Children = children.Count };
        string prefix = path.Length == 0 ? "" : path + ".";
        for (int i = 0; i < children.Count; i++)
            Visit(children[i], pid, viewport, prefix + i, cells, live, index, files, fileGroup, proxy, table, document);
    }

    // A decorative image may be absent from the named cells. Retain its
    // identity and geometry only for read-only checks, never as an action key.
    static Tuple<int[], Rect> LinkIcon(UI link, int pid)
    {
        var children = link.CachedChildren;
        if (children == null || !link.Cached.IsEnabled) return null;
        var r = link.Cached.BoundingRectangle;
        var center = new Point(Math.Floor(r.Left + r.Width/2), Math.Floor(r.Top + r.Height/2));
        Tuple<int[], Rect> icon = null;
        foreach (UI child in children)
        {
            var info = child.Cached;
            var box = info.BoundingRectangle;
            if (info.IsOffscreen || !box.Contains(center)) continue;
            if (icon != null || info.ProcessId != pid || info.ControlType != ControlType.Image ||
                !info.IsEnabled || info.IsPassword || !r.Contains(box) ||
                (bool)child.GetCachedPropertyValue(UI.IsInvokePatternAvailableProperty) ||
                (!String.IsNullOrWhiteSpace(info.Name) && info.Name != link.Cached.Name) ||
                (child.CachedChildren != null && child.CachedChildren.Count != 0)) return null;
            var id = (int[])child.GetCachedPropertyValue(UI.RuntimeIdProperty);
            if (id.Length == 0) return null;
            icon = Tuple.Create(id, box);
        }
        return icon;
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
                if (c.State != null) w.Write(c.State);
                w.Write(c.Runtime.Length);
                foreach (var part in c.Runtime) w.Write(part);
                w.Write(c.Bounds.X); w.Write(c.Bounds.Y); w.Write(c.Bounds.Width); w.Write(c.Bounds.Height);
            }
            var digest = hash.ComputeHash(buffer.GetBuffer(), 0, (int)buffer.Length);
            return BitConverter.ToString(digest, 0, 16).Replace("-", "").ToLowerInvariant();
        }
    }

    static string Parent(string path)
    {
        int dot = path.LastIndexOf('.');
        return dot < 0 ? "" : path.Substring(0, dot);
    }

    static bool Under(string path, string parent)
    {
        return path == parent || path.StartsWith(parent + ".", StringComparison.Ordinal);
    }

    static string CommonBranch(IEnumerable<Cell> group)
    {
        string branch = group.First().Key;
        foreach (var c in group)
            while (branch.Length != 0 && !Under(c.Key, branch)) branch = Parent(branch);
        return branch;
    }

    static IEnumerable<List<Cell>> Bands(List<Cell> cells)
    {
        // Anchor to the first center, so a tall container cannot chain neighboring lines together.
        cells.Sort((a, b) => a.Center.CompareTo(b.Center));
        for (int start = 0, end; start < cells.Count; start = end)
        {
            var first = cells[start];
            end = start + 1;
            while (end < cells.Count && cells[end].Center - first.Center <=
                Math.Max(2, Math.Min(8, Math.Min(first.Bounds.Height, cells[end].Bounds.Height) / 3))) end++;
            yield return cells.GetRange(start, end - start);
        }
    }

    // A known file is an equality probe only. Neither its name nor any action
    // locator goes into a reply, a general rows snapshot, or a row fingerprint.
    static readonly Regex CredentialLabel = new Regex(CredentialPattern,
        RegexOptions.IgnoreCase | RegexOptions.CultureInvariant, TimeSpan.FromMilliseconds(50));
    static readonly Regex FilePrivate = new Regex(CredentialPattern +
        @"|[\p{Cc}\p{Cf}@]|(?:^|[^a-z0-9])(?:sk-|gh[pousr]_|xox[baprs]-|otp\b|pin\b)",
        RegexOptions.IgnoreCase | RegexOptions.CultureInvariant, TimeSpan.FromMilliseconds(50));
    static readonly Regex OpaqueId = new Regex(@"[a-z0-9]{26,}",
        RegexOptions.IgnoreCase | RegexOptions.CultureInvariant, TimeSpan.FromMilliseconds(50));
    static readonly Regex FileField = new Regex(
        @"\A(?:(?<size>(?:[0-9]{1,5}|[0-9]{1,3}(?:,[0-9]{3}){1,3})(?:\.[0-9]{1,3})? ?(?:[kmgt]i?b?|b|bytes?|字节))|" +
        @"(?<time>(?:(?:19|20)[0-9]{2}[-/.年](?:0?[1-9]|1[0-2])[-/.月](?:0?[1-9]|[12][0-9]|3[01])日?|今天|昨天|today|yesterday)" +
        @"(?:[ T](?:[01]?[0-9]|2[0-3]):[0-5][0-9](?::[0-5][0-9])?)?|(?:[01]?[0-9]|2[0-3]):[0-5][0-9](?::[0-5][0-9])?)|" +
        @"(?<status>正常|可用|已完成|完成|成功|失败|已上传|上传中|上传成功|上传失败|已保存|已处理|处理中|待处理|待审核|审核中|已通过|未通过|" +
        @"已审核|审核通过|已拒绝|已失效|已过期|未使用|已使用|有效|无效|解析中|解析成功|解析失败|已下单|未下单|" +
        @"ready|normal|available|pending|processing|uploaded|uploading|saved|completed?|success|failed|approved|rejected|expired|in review))\z",
        RegexOptions.IgnoreCase | RegexOptions.CultureInvariant, TimeSpan.FromMilliseconds(50));

    sealed class FileMask
    {
        internal Rect Bounds;
        internal string Group, Kind, AggregatePath;
        internal bool Container;
    }

    sealed class FileScan
    {
        internal readonly Dictionary<string,int> Names = new Dictionary<string,int>(StringComparer.Ordinal);
        // HTML cells may be sibling DataItems. Keep their raw paths for mask
        // ancestry and join only explicit single-row cells in the same table.
        internal readonly Dictionary<string,string> GridRows = new Dictionary<string,string>();
        internal string Group(string path)
        {
            string row;
            return GridRows.TryGetValue(path, out row) ? row : path;
        }
        internal readonly List<FileMask> Masks = new List<FileMask>();
        internal readonly SortedSet<string> Diagnostics = new SortedSet<string>(StringComparer.Ordinal);
        internal bool Protected, Unconfirmed;

        // Some UIA list providers repeat all child labels in the list name.
        // Only discount a mask made entirely of known names and safe fields,
        // and only for the actual Text descendants of that structural node.
        internal bool IsAggregate(string name)
        {
            if (name.Length > 4096) return false;
            bool known = false;
            var parts = name.Split(new[] { ' ', '\r', '\n', '\t' }, StringSplitOptions.RemoveEmptyEntries);
            for (int i = 0; i < parts.Length; i++)
            {
                var part = parts[i];
                if (Names.ContainsKey(part)) known = true;
                else if (part.Length <= 36 && FileField.IsMatch(part)) continue;
                // UIA can join a number and unit, date and time, or status with spaces.
                else if (i + 1 < parts.Length && part.Length + parts[i+1].Length < 36 &&
                    FileField.IsMatch(part + " " + parts[i+1])) i++;
                else return false;
            }
            return known;
        }
    }

    static void AddFileCell(FileScan files, List<Cell> cells, string group, Rect box,
        string name, ControlType type, bool hidden, bool proxy, bool wrapper, bool container, string path)
    {
        if (!hidden && String.IsNullOrWhiteSpace(name)) return;
        // Aggregate accessibility names can contain multiple labels, line breaks
        // and long file names. Use their physical Text children instead.
        if (!hidden && wrapper && container && !CredentialLabel.IsMatch(name)) return;
        int index;
        bool known = files.Names.TryGetValue(name, out index);
        if (!known && (hidden || name.Length > 4096 || FilePrivate.IsMatch(name) || OpaqueId.IsMatch(name) || Sensitive.IsMatch(name)))
        {
            string kind = hidden ? "editor" : name.Length > 4096 ? "private" : CredentialLabel.IsMatch(name) ? "credential" :
                FilePrivate.IsMatch(name) ? "private" : "opaque";
            files.Masks.Add(new FileMask { Group = group, Bounds = box, Container = container, Kind = kind,
                AggregatePath = container && group == path && !hidden && !proxy && kind != "credential" &&
                    files.IsAggregate(name) ? path : null });
            return;
        }
        if (type != ControlType.Text && type != ControlType.Hyperlink &&
            type != ControlType.Custom && type != ControlType.DataItem && type != ControlType.ListItem &&
            type != ControlType.StatusBar) return;
        if (known)
            cells.Add(new Cell { Key = group, Bounds = box, FileIndex = index, ValueProxy = proxy,
                Type = type == ControlType.Text ? "Text" : null });
        else if (proxy) return;
        else if (name.Length <= 255 && name.IndexOf('.') >= 0 && name.IndexOfAny(Path.GetInvalidFileNameChars()) < 0 &&
            Desktop.DataExtensions.Contains(Path.GetExtension(name)))
            cells.Add(new Cell { Key = group, Bounds = box }); // competing file on a flat provider
        else if (name.Length <= 36)
        {
            var field = FileField.Match(name.Trim());
            if (field.Success) cells.Add(new Cell { Key = group, Bounds = box, Name = field.Value,
                Type = field.Groups["size"].Success ? "size" : field.Groups["time"].Success ? "time" : "status" });
        }
    }

    internal static object FileRows(UI root, int pid, Step step)
    {
        var names = (step.text ?? "").Split('|');
        if (step.op != "fileRows" || step.name != null || step.key != null || step.id != null || step.row != null ||
            step.control != null || step.snapshot != null || step.expect != null || step.waitMs != null || step.type != null ||
            step.minIdleSeconds != null || step.offset != null || step.limit != null || names.Length > 16 ||
            names.Distinct(StringComparer.Ordinal).Count() != names.Length || names.Any(s => s.Length < 3 || s.Length > 255 ||
            s.Trim() != s || s[0] == '.' || s.IndexOfAny(Path.GetInvalidFileNameChars()) >= 0 || FilePrivate.IsMatch(s) || OpaqueId.IsMatch(s) ||
            !Desktop.DataExtensions.Contains(Path.GetExtension(s))))
            throw new ArgumentException("Use fileRows alone with 1-16 distinct non-sensitive data filenames separated by |.");
        var files = new FileScan();
        for (int i = 0; i < names.Length; i++) files.Names.Add(names[i], i);
        var tree = root.GetUpdatedCache(Properties(false, true));
        var cells = new List<Cell>();
        new Rows(null).Visit(tree, pid, Viewport(tree), "", cells, false, false, files);
        var counts = new int[names.Length];
        var rows = new List<object>();
        bool ambiguous = false;
        foreach (var band in Bands(cells))
        {
            var hits = band.Where(c => c.FileIndex.HasValue).OrderBy(c => c.Bounds.Width).ToArray();
            if (hits.Length == 0) continue;
            // A link, text child and second UIA view can all describe one file.
            // Distinct files side by side cannot safely share visual-line metadata.
            var first = hits[0];
            if (hits.Any(c => c.FileIndex != first.FileIndex || !c.Bounds.IntersectsWith(first.Bounds)))
            { ambiguous = true; continue; }
            // Keep metadata inside the matching UIA list/row, even when two panes
            // align perfectly. A flat view must have only one file on this line.
            var groups = new HashSet<string>(hits.Select(c => files.Group(c.Key)));
            var fields = band.Where(c => !c.FileIndex.HasValue && c.Type != null && groups.Contains(files.Group(c.Key))).GroupBy(c => c.Type).ToArray();
            bool blocked = false, metadataWithheld = false;
            bool text = hits.Any(c => c.Type == "Text");
            foreach (var mask in files.Masks)
            {
                if (mask.Bounds.Top >= first.Bounds.Bottom || mask.Bounds.Bottom <= first.Bounds.Top) continue;
                if (mask.AggregatePath != null && hits.Any(c => c.Type == "Text" && Under(c.Key, mask.AggregatePath) &&
                    mask.Bounds.Contains(c.Bounds))) continue;
                files.Protected = true;
                bool overlap = mask.Bounds.IntersectsWith(first.Bounds);
                files.Diagnostics.Add(mask.Kind);
                if (overlap) files.Diagnostics.Add("target_overlap");
                if (mask.Container) files.Diagnostics.Add("container");
                if (mask.Bounds.Height >= first.Bounds.Height * 3) files.Diagnostics.Add("spanning_mask");
                bool sameGroup = groups.Contains(files.Group(mask.Group));
                if (!sameGroup) files.Diagnostics.Add("other_group");
                if (mask.Kind != "opaque") files.Diagnostics.Add("hard_line");
                if (mask.Kind != "opaque" || overlap || !text) { blocked = true; continue; }
                if (sameGroup || fields.Any(g => g.Any(c => c.Bounds.IntersectsWith(mask.Bounds))))
                    metadataWithheld = true;
            }
            if (blocked) continue;
            if (hits.All(c => c.ValueProxy) && (metadataWithheld || !fields.Any(g => (g.Key == "size" || g.Key == "time") &&
                g.Any(c => !c.Bounds.IntersectsWith(first.Bounds)))))
            { files.Unconfirmed = true; files.Diagnostics.Add("metadata_unverified"); continue; }
            if (band.Any(c => c.Type == null && !c.FileIndex.HasValue && groups.Contains(files.Group(c.Key))) ||
                fields.Any(g => g.Select(c => c.Name).Distinct().Count() != 1))
            { ambiguous = true; continue; }
            int index = first.FileIndex.Value;
            counts[index]++;
            if (rows.Count == 200) continue;
            var r = first.Bounds;
            if (metadataWithheld) files.Diagnostics.Add("metadata_withheld");
            var metadata = metadataWithheld ? new Dictionary<string,string>() : fields.ToDictionary(g => g.Key, g => g.First().Name);
            rows.Add(new { index, rect = new[] { r.X, r.Y, r.Width, r.Height }, metadata, metadataWithheld });
        }
        return new { readOnly = true, matched = rows.Count != 0, counts, rows, ambiguous, truncated = counts.Sum() > rows.Count,
            diagnostics = files.Diagnostics.ToArray(), protectedRows = files.Protected, unconfirmedRows = files.Unconfirmed, reason = ambiguous ? "ambiguous" :
                rows.Count > 0 ? "matched" : files.Protected ? "protected_row" : files.Unconfirmed ? "unconfirmed_row" : "no_visible_match" };
    }

    void Group(List<Cell> cells, bool menuView = false)
    {
        using (var hash = observing ? null : SHA256.Create())
        foreach (var band in Bands(cells))
        {
            if (band.Any(c => c.Protected)) continue;
            var ordered = band.OrderBy(c => c.Bounds.X).ThenBy(c => c.Key, StringComparer.Ordinal).ToArray();
            // A link and its text often expose identical labels and rectangles. Keep the
            // invokable representative, but bind the token to every member of the group.
            var unique = ordered.GroupBy(c => new { c.Name, c.Bounds }).Select(group => {
                // A disabled link can still have an enabled, invokable Text child.
                var cell = group.OrderByDescending(c => c.Type == "CheckBox").ThenByDescending(IsChoice).ThenByDescending(c => c.Invokable && c.Enabled)
                    .ThenByDescending(c => c.Invokable).First();
                if (group.Count() > 1) cell.Duplicates = group.ToArray();
                return cell;
            }).ToArray();
            if (observing)
            {
                lines.Add(new Line { Cells=unique });
                continue;
            }
            // Include even the redundant text nodes in the common ancestor and fingerprint.
            string branch = CommonBranch(ordered);
            if (!branches.ContainsKey(branch)) branch = Parent(branch);
            var line = new Line { Token = (view == null ? "" : "v.") + Fingerprint(window, ordered, hash), Cells = unique, Branch = branch,
                Members = menuView ? ordered : null };
            lines.Add(line);
        }
    }

    // A previous row is only a locator. Walk the selected window's control view again,
    // checking every ancestor, then rebuild the entire local band (including hidden duplicates).
    // Only an identical previously disclosed row can use this path. Mutations also
    // require current provider references and a fresh point hit test in Desktop.
    internal object TryRead(UI root, int pid, string target, Step step)
    {
        if (step.op != "read") return null;
        var local = TryBranch(root, pid, target, step, false);
        return local == null ? null : local.Resolve(step).Read("subtree");
    }

    internal Rows TryBranch(UI root, int pid, string target, Step step, bool live = true)
    {
        if (!Matches(target, snapshot)) return null;
        var line = lines.SingleOrDefault(l => l.Token == step.row);
        if (line == null || line.Branch.Length == 0) return null;
        var local = CaptureBranch(root, pid, line.Branch, live);
        return local != null && local.lines.Any(l => l.Token == line.Token) ? local : null;
    }

    Rows CaptureBranch(UI root, int pid, string branch, bool live)
    {
        try
        {
            // Request only runtime IDs for siblings. Polling every child's bounds and
            // protection flags here would make a flat list almost as costly as a full scan.
            var route = new CacheRequest { TreeScope = TreeScope.Element | TreeScope.Children,
                TreeFilter = Automation.ControlViewCondition, AutomationElementMode = AutomationElementMode.Full };
            var identity = new CacheRequest { TreeScope = TreeScope.Element };
            foreach (var p in new[] { UI.ControlTypeProperty, UI.ProcessIdProperty, UI.IsPasswordProperty,
                UI.IsOffscreenProperty, UI.BoundingRectangleProperty }) identity.Add(p);
            var node = root;
            var viewport = new Rect(GetSystemMetrics(76), GetSystemMetrics(77), GetSystemMetrics(78), GetSystemMetrics(79));
            string path = "";
            foreach (string part in branch.Split('.'))
            {
                var level = node.GetUpdatedCache(identity);
                if (!SameBranch(level, pid, path)) return null;
                if (path.Length == 0) viewport.Intersect(level.Cached.BoundingRectangle);
                var parent = branches[path];
                path = path.Length == 0 ? part : path + "." + part;
                var child = branches[path];
                int index = Int32.Parse(part);
                // HWND-backed controls can skip all siblings. Always verify the native
                // parent and process before using the handle, then recheck the UIA identity.
                if (parent.Handle != 0 && child.Handle != 0)
                {
                    var handle = new IntPtr(child.Handle);
                    int owner;
                    if (GetParent(handle) != new IntPtr(parent.Handle) ||
                        GetWindowThreadProcessId(handle, out owner) == 0 || owner != pid) return null;
                    node = UI.FromHandle(handle);
                }
                else if (!live && index < 4 && parent.Children > 32)
                {
                    // Short paths into a wide list need only the leading siblings.
                    var walker = TreeWalker.ControlViewWalker;
                    node = walker.GetFirstChild(node);
                    for (int i = 0; i < index && node != null; i++) node = walker.GetNextSibling(node);
                }
                else
                {
                    var children = node.GetUpdatedCache(route).CachedChildren;
                    if (children == null || index >= children.Count) return null;
                    node = children[index];
                }
                if (node == null || !SameId(node, path)) return null;
            }
            var tree = node.GetUpdatedCache(Properties(live));
            if (!SameBranch(tree, pid, path)) return null;
            var local = new Rows(window);
            var cells = new List<Cell>();
            local.Visit(tree, pid, viewport, path, cells, live, false);
            local.Group(cells);
            return local;
        }
        catch (ElementNotAvailableException) { return null; }
        catch (ArgumentException) { return null; }
        catch (COMException) { return null; }
    }

    bool SameBranch(UI node, int pid, string path)
    {
        var info = node.Cached;
        return info.ProcessId == pid && !info.IsPassword && !info.IsOffscreen && info.ControlType != ControlType.Edit &&
            SameId(node, path);
    }

    bool SameId(UI node, string path)
    {
        Branch branch;
        return branches.TryGetValue(path, out branch) && branch.Id.Length != 0 &&
            branch.Id.SequenceEqual((int[])node.GetCachedPropertyValue(UI.RuntimeIdProperty));
    }

    internal static void ValidateRefresh(Step[] steps)
    {
        if (steps.Length < 1 || steps.Length > 4 || steps.Any(s => s == null || s.op != "refreshRows" ||
            String.IsNullOrWhiteSpace(s.row) || String.IsNullOrWhiteSpace(s.key) || s.snapshot != null ||
            s.text != null || s.expect != null || s.id != null || s.control != null || s.type != null ||
            s.offset != null || s.limit != null || s.waitMs != null || s.minIdleSeconds != null) ||
            steps.Select(s => s.row).Distinct().Count() != steps.Length)
            throw new ArgumentException("Use only 1-4 refreshRows steps with distinct rows, each with row, key and optional exact name.");
    }

    // A visual band may include unrelated siblings. Never disclose a changed band
    // from a partial tree. Reapply the whole-window protection rules once per batch.
    internal static object Refresh(UI root, int pid, IntPtr handle, string target, Step[] steps, ref Rows page)
    {
        var prior = page;
        page = null;
        if (prior == null || !prior.Matches(target, prior.snapshot)) return RefreshMiss("baseline_unavailable");
        var before = Vision.Geometry(handle);
        if (prior.frame != null && before.Diff(prior.frame) != "stable") return RefreshMiss("display_changed");
        var selected = new Line[steps.Length];
        var anchors = new Cell[steps.Length];
        for (int i = 0; i < steps.Length; i++)
        {
            var s = steps[i];
            var line = prior.lines.SingleOrDefault(l => l.Token == s.row);
            if (line == null) return RefreshMiss("row_changed");
            var anchor = line.Cells.SingleOrDefault(c => c.Key == s.key);
            if (anchor == null || anchor.Name.Length == 0 || (s.name != null && anchor.Name != s.name))
                return RefreshMiss("anchor_changed");
            if (!prior.UniqueLabel(anchor.Name)) return RefreshMiss("ambiguous_label");
            if (line.Cells.Length > 16) return RefreshMiss("row_too_wide");
            selected[i] = line;
            anchors[i] = anchor;
        }

        var current = new Line[steps.Length];
        var scans = new Dictionary<string, Rows>();
        string reason = "unchanged";
        for (int i = 0; i < steps.Length; i++)
        {
            var branch = selected[i].Branch;
            if (branch.Length == 0) { reason = "no_local_container"; break; }
            Rows local;
            if (!scans.TryGetValue(branch, out local))
                scans[branch] = local = prior.CaptureBranch(root, pid, branch, false);
            if (local == null) { reason = "container_changed"; break; }
            if (!local.UniqueLabel(anchors[i].Name)) { reason = "label_changed"; break; }
            current[i] = local.lines.SingleOrDefault(l => l.Token == steps[i].row);
            if (current[i] == null) { reason = "row_changed"; break; }
        }

        bool full = reason != "unchanged";
        var next = prior;
        if (full)
        {
            next = Capture(root, pid, target);
            for (int i = 0; i < steps.Length; i++)
            {
                string failure = prior.Rebind(next, selected[i], anchors[i], out current[i]);
                if (failure != null) return RefreshMiss(failure, "window");
            }
        }
        string scope = full ? "window" : "subtree";
        for (int i = 0; i < current.Length; i++)
        for (int j = 0; j < current[i].Cells.Length; j++)
        {
            var old = selected[i].Cells[j].Icon;
            var fresh = current[i].Cells[j].Icon;
            if (old == null ? fresh != null : fresh == null || old.Item2 != fresh.Item2 || !old.Item1.SequenceEqual(fresh.Item1))
                return RefreshMiss("image_changed", scope, i, j);
        }
        var issue = CheckVisible(handle, pid, current, scope);
        if (issue != null) return issue;
        if (Vision.Geometry(handle).Diff(before) != "stable") return RefreshMiss("display_changed", scope);
        if (!prior.Matches(target, prior.snapshot)) return RefreshMiss("baseline_expired", scope);
        page = next;
        return new { readOnly = true, verified = true, scope, reason, snapshot = next.snapshot,
            documents = full ? next.documents : null, documentState = full ? next.DocumentState : null,
            rows = current.Select(Describe).ToArray() };
    }

    static object RefreshMiss(string reason, string scope = "none", int? failedStepIndex = null,
        int? failedCellIndex = null, string detail = null)
    {
        return new { readOnly = true, verified = false, scope, reason, failedStepIndex, failedCellIndex, detail,
            needsFreshRows = true, snapshot = (string)null, rows = new object[0] };
    }

    bool UniqueLabel(string name)
    {
        return lines.SelectMany(l => l.Cells).Where(c => c.Name == name).Take(2).Count() == 1;
    }

    string Rebind(Rows next, Line previous, Cell anchor, out Line line)
    {
        line = next.lines.SingleOrDefault(l => l.Cells.Any(c => c.Key == anchor.Key));
        if (line == null) return "missing_or_protected";
        var bound = line.Cells.Single(c => c.Key == anchor.Key);
        if (bound.Name != anchor.Name || bound.Type != anchor.Type || anchor.Runtime.Length == 0 ||
            !bound.Runtime.SequenceEqual(anchor.Runtime)) return "anchor_changed";
        if (!next.UniqueLabel(anchor.Name)) return "ambiguous_label";
        if (bound.Original != anchor.Original || bound.Bounds != anchor.Bounds) return "anchor_moved";
        if (line.Branch != previous.Branch || line.Cells.Length != previous.Cells.Length) return "layout_changed";
        for (int i = 0; i < line.Cells.Length; i++)
        {
            var old = previous.Cells[i];
            var fresh = line.Cells[i];
            if (old.Key != fresh.Key || old.Type != fresh.Type || old.Original.TopLeft != fresh.Original.TopLeft ||
                old.Original.Height != fresh.Original.Height) return "layout_changed";
            // Chromium may replace a static text leaf and resize it on a status update.
            if (!old.Runtime.SequenceEqual(fresh.Runtime) && (old.Type != "Text" || old.Name == fresh.Name ||
                !SameContainer(next, Parent(old.Key)))) return "cell_replaced";
        }
        return SameContainer(next, Parent(anchor.Key)) ? null : "container_changed";
    }

    bool SameContainer(Rows next, string start)
    {
        for (string path = start; ; path = Parent(path))
        {
            Branch old, fresh;
            if (!branches.TryGetValue(path, out old) || !next.branches.TryGetValue(path, out fresh) ||
                old.Id.Length == 0 || !old.Id.SequenceEqual(fresh.Id) || old.Handle != fresh.Handle) return false;
            if (path.Length == 0) return true;
        }
    }

    static bool RefreshHit(Cell c, UI hit, int pid)
    {
        if (hit == null || hit.Cached.ProcessId != pid || hit.Cached.IsOffscreen || hit.Cached.IsPassword ||
            hit.Cached.BoundingRectangle != c.Original || hit.Cached.Name != c.Name) return false;
        var id = (int[])hit.GetCachedPropertyValue(UI.RuntimeIdProperty);
        return id.Length != 0 && (c.Duplicates ?? new[] { c }).Any(d => d.Original == c.Original &&
            d.Runtime.SequenceEqual(id) && hit.Cached.ControlType.ProgrammaticName == "ControlType." + d.Type &&
            hit.Cached.IsEnabled == d.Enabled && (c.State == null || (d == c &&
            Convert.ToString(hit.GetCachedPropertyValue(TogglePattern.ToggleStateProperty, true)) == c.State)));
    }

    // Explain an already rejected hit using only its cached properties. Never
    // return provider values or probe another control to diagnose the failure.
    static string PointMismatch(Cell c, UI hit, int pid)
    {
        if (hit == null || hit.Cached.ProcessId != pid || hit.Cached.IsOffscreen || hit.Cached.IsPassword)
            return "unavailable";
        var info = hit.Cached;
        if (c.Type == "Hyperlink" && info.ControlType == ControlType.Image) return "unbound_image";
        if (info.ControlType == null || !(c.Duplicates ?? new[] { c }).Any(d =>
            info.ControlType.ProgrammaticName == "ControlType." + d.Type)) return "role_mismatch";
        if (info.BoundingRectangle != c.Original) return "bounds_mismatch";
        if (info.Name != c.Name) return "label_mismatch";
        return "identity_or_state_mismatch";
    }

    static bool IconHit(Cell c, UI hit, int pid)
    {
        if (hit == null) return false;
        var info = hit.Cached;
        return info.ControlType == ControlType.Image && info.ProcessId == pid && !info.IsPassword &&
            !info.IsOffscreen && info.IsEnabled && info.BoundingRectangle == c.Icon.Item2 &&
            c.Icon.Item1.SequenceEqual(hit.GetRuntimeId()) && (String.IsNullOrWhiteSpace(info.Name) || info.Name == c.Name) &&
            !(bool)hit.GetCachedPropertyValue(UI.IsInvokePatternAvailableProperty) && !info.IsKeyboardFocusable &&
            !(bool)hit.GetCachedPropertyValue(UI.IsValuePatternAvailableProperty) && !Sensitive.IsMatch(info.AutomationId ?? "");
    }

    static object CheckVisible(IntPtr handle, int pid, Line[] rows, string scope)
    {
        var cache = Properties(false);
        cache.TreeScope = TreeScope.Element;
        if (rows.Any(row => row.Cells.Any(c => c.Icon != null)))
        {
            cache.AutomationElementMode = AutomationElementMode.Full;
            cache.Add(UI.AutomationIdProperty);
            cache.Add(UI.IsKeyboardFocusableProperty);
            cache.Add(UI.IsValuePatternAvailableProperty);
        }
        int? step = null, cell = null;
        try
        {
            using (cache.Activate())
            for (int i = 0; i < rows.Length; i++)
            {
                step = i;
                var row = rows[i];
                var box = Rect.Empty;
                foreach (var c in row.Cells) box.Union(c.Bounds);
                var area = System.Drawing.Rectangle.FromLTRB((int)Math.Floor(box.Left), (int)Math.Floor(box.Top),
                    (int)Math.Ceiling(box.Right), (int)Math.Ceiling(box.Bottom));
                if (Vision.Cover(handle, area) != null) return RefreshMiss("covered",scope,i);
                for (int j = 0; j < row.Cells.Length; j++)
                {
                    cell = j;
                    var c = row.Cells[j];
                    if (c.Bounds != c.Original || c.Bounds.Width < 2 || c.Bounds.Height < 2) return RefreshMiss("clipped",scope,i,j);
                    var p = Desktop.Center(c);
                    if (Vision.PointOwner(handle, p) != null) return RefreshMiss("covered",scope,i,j);
                    var hit = UI.FromPoint(new Point(p.X, p.Y));
                    if (RefreshHit(c, hit, pid)) continue;
                    if (c.Icon == null) return RefreshMiss("point_mismatch",scope,i,j,PointMismatch(c,hit,pid));
                    if (!IconHit(c, hit, pid)) return RefreshMiss("image_mismatch",scope,i,j);
                    if (Vision.PointOwner(handle, p) != null) return RefreshMiss("covered",scope,i,j);
                    var parent = TreeWalker.RawViewWalker.GetParent(hit, cache);
                    if (!RefreshHit(c, parent, pid) || parent.Cached.ControlType != ControlType.Hyperlink ||
                        !c.Runtime.SequenceEqual(parent.GetRuntimeId())) return RefreshMiss("image_parent_mismatch",scope,i,j);
                    // Chromium can answer the first query from an earlier hit test
                    // while resolving a newly overlaid sibling in the renderer.
                    if (Vision.PointOwner(handle, p) != null) return RefreshMiss("covered",scope,i,j);
                    if (!IconHit(c, UI.FromPoint(new Point(p.X, p.Y)), pid)) return RefreshMiss("image_mismatch",scope,i,j);
                }
                cell = null;
                if (Vision.Cover(handle, area) != null) return RefreshMiss("covered",scope,i);
            }
            return null;
        }
        catch (ElementNotAvailableException) { return RefreshMiss("point_unavailable",scope,step,cell); }
        catch (InvalidOperationException) { return RefreshMiss("point_unavailable",scope,step,cell); }
        catch (COMException) { return RefreshMiss("point_unavailable",scope,step,cell); }
    }

    List<Line> Filter(string text)
    {
        return String.IsNullOrEmpty(text) ? lines : lines.Where(line =>
            line.Cells.Any(c => c.Name.IndexOf(text, StringComparison.OrdinalIgnoreCase) >= 0)).ToList();
    }

    internal void ExcludeLabels(HashSet<string> seen, Func<string, bool> accept)
    {
        foreach (var line in lines)
            foreach (var cell in line.Cells)
                if (accept(cell.Name)) seen.Add(Vision.Normalize(cell.Name));
    }

    static object Describe(Line line)
    {
        return new { row = line.Token, cells = line.Cells.Select(c => c.Describe()).ToArray() };
    }

    // A browser status popup away from the selected rows is harmless. Check
    // both samples against every returned cell and the unfiltered landmark.
    void CheckRecovery(Step step, IEnumerable<Line> selected, List<Vision.Obstruction> covers)
    {
        if (lines.Count == 0) throw new Vision.PointException("document_empty","view");
        var cells = selected.SelectMany(l=>l.Cells);
        if (step.expect != null)
        {
            var labels = lines.SelectMany(l=>l.Cells).Where(c=>c.Name==step.expect).Take(2).ToArray();
            if (labels.Length != 1) throw new Vision.PointException("landmark_not_unique_or_missing","view");
            cells = cells.Concat(labels);
        }
        foreach (var cell in cells)
        {
            var b = cell.Bounds;
            if (covers.Any(c => new Rect(c.rect[0],c.rect[1],c.rect[2],c.rect[3]).IntersectsWith(b)))
                throw new Vision.PointException("covered","view");
            if (b != cell.Original || b.Width < 2 || b.Height < 2 ||
                Vision.ChildPoint(documentWindow,view.Handle,Desktop.Center(cell)) != "self")
                throw new Vision.PointException("cell_not_on_renderer","view");
        }
    }

    internal object Page(Step step) { return Page(step,null); }

    // An observation describes the application as it is now. It conveys no
    // proof of a server refresh and issues no actionable row or snapshot.
    object Observation(Step step, List<Vision.Obstruction> covers, bool? foreground)
    {
        var selected = Filter(step.text);
        if (selected.Count > 20) throw new Vision.PointException("narrow_filter","view");
        CheckRecovery(step,selected,covers);
        if (selected.Count == 0) throw new Vision.PointException("no_visible_match","view");
        var rows = selected.Select(line=>new { cells=line.Cells.Select(c=>new {
            name=Desktop.Short(c.Name), type=c.Type, state=c.State, truncated=c.Name.Length>180,
            rect=new[]{c.Bounds.X,c.Bounds.Y,c.Bounds.Width,c.Bounds.Height}
        }).ToArray() }).ToArray();
        return new { readOnly=true,scope="renderer",verified=true,reason="visible_rows",foreground,
            serverFreshness="unknown",total=rows.Length,rows };
    }

    object Page(Step step, List<Vision.Obstruction> covers)
    {
        var matches = Filter(step.text);
        int offset = step.offset ?? 0;
        offset = offset < 0 ? Math.Max(0, matches.Count + offset) : Math.Min(matches.Count, offset);
        var selected = matches.Skip(offset).Take(step.limit ?? 40);
        if (covers != null) CheckRecovery(step,selected,covers);
        var page = selected.Select(Describe).ToArray();
        int next = offset + page.Length;
        if (view != null) return new { readOnly=true, scope="renderer", verified=true, reason="renderer_hit", view,
            total=matches.Count, offset, next=next < matches.Count ? (int?)next : null, rows=page };
        return new { snapshot, total = matches.Count, offset, next = next < matches.Count ? (int?)next : null,
            rows = page, documents, documentState = DocumentState };
    }

    internal const int DefaultWaitMs = 1500, MaxWaitMs = 10000;

    // Event payloads can contain private text. Keep only a wakeup, never the sender or values.
    internal sealed class Watch : IDisposable
    {
        readonly UI root;
        readonly int waitMs;
        volatile TaskCompletionSource<bool> wake = new TaskCompletionSource<bool>();
        readonly AutomationPropertyChangedEventHandler property;
        readonly StructureChangedEventHandler structure;
        bool properties, structures;
        internal bool Verified { get; private set; }

        internal Watch(UI root, int waitMs, bool viewOnly = false)
        {
            this.root = root;
            this.waitMs = waitMs;
            if (waitMs == 0) return;
            property = (sender, args) => wake.TrySetResult(true);
            structure = (sender, args) => wake.TrySetResult(true);
            try
            {
                Automation.AddAutomationPropertyChangedEventHandler(root, TreeScope.Subtree, property, viewOnly ?
                    new[] { UI.IsOffscreenProperty, UI.IsEnabledProperty, UI.BoundingRectangleProperty } :
                    new[] { UI.NameProperty, UI.IsOffscreenProperty, UI.IsEnabledProperty, UI.BoundingRectangleProperty,
                        UI.IsPasswordProperty, UI.IsInvokePatternAvailableProperty, TogglePattern.ToggleStateProperty });
                properties = true;
                Automation.AddStructureChangedEventHandler(root, TreeScope.Subtree, structure);
                structures = true;
            }
            // Some providers offer no events. Still perform a live read at the deadline.
            catch (NotSupportedException) { }
            catch (COMException) { }
            catch { Dispose(); throw; }
        }

        public void Dispose()
        {
            try { if (structures) Automation.RemoveStructureChangedEventHandler(root, structure); }
            finally { if (properties) Automation.RemoveAutomationPropertyChangedEventHandler(root, property); }
        }

        // Recheck immediately and on coalesced UIA events. A provider that
        // never sends events still gets one read at the deadline.
        internal bool Until(Func<bool> ready)
        {
            var timer = Stopwatch.StartNew();
            for (int scan = 0; ; scan++)
            {
                var signal = wake = new TaskCompletionSource<bool>();
                if (ready()) return true;
                int remaining = waitMs - (int)timer.ElapsedMilliseconds;
                if (remaining <= 0) return false;
                if (scan == 3) { Task.Delay(remaining).Wait(); return ready(); }
                if (!signal.Task.Wait(remaining)) return ready();
            }
        }

        internal object Compare(Desktop.Target target, Rows before, Step step, out Rows after, bool immediate = false)
        {
            var timer = Stopwatch.StartNew();
            bool notified = waitMs > 0 && (immediate ? wake.Task.IsCompleted : wake.Task.Wait(waitMs));
            long waited = timer.ElapsedMilliseconds;
            var old = before.Filter(step.text);
            var known = new HashSet<string>(old.Select(l => l.Token));
            int limit = step.limit ?? 40;
            // A queued local batch may already be ready. Arm the next wake before
            // scanning so that changes during the scan are coalesced, never lost.
            // Limit expensive tree reads during animation. Never replay an action.
            bool finalRead = waitMs == 0 || (!immediate && !notified);
            for (int scan = 1; ; scan++)
            {
                if (immediate && !finalRead) wake = new TaskCompletionSource<bool>();
                target.Check();
                after = Capture(UI.FromHandle(target.Handle), target.Owner, target.Token);
                target.Check();
                var current = after.Filter(step.text);
                var fresh = new HashSet<string>(current.Select(l => l.Token));
                var added = current.Where(l => !known.Contains(l.Token)).ToArray();
                var removed = old.Where(l => !fresh.Contains(l.Token)).Select(l => l.Token).ToArray();
                bool changed = added.Length != 0 || removed.Length != 0;
                Verified = step.expect == null ? changed : added.Any(l => l.Cells.Any(c => c.Name == step.expect));
                int remaining = waitMs - (int)timer.ElapsedMilliseconds;
                if (!Verified && !finalRead && remaining > 0)
                {
                    long start = timer.ElapsedMilliseconds;
                    if (immediate && scan < 4)
                    {
                        finalRead = !wake.Task.Wait(remaining);
                        notified |= !finalRead;
                    }
                    else
                    {
                        Task.Delay(remaining).Wait();
                        finalRead = true;
                    }
                    waited += timer.ElapsedMilliseconds - start;
                    continue;
                }
                return new { after.snapshot, after.documents, documentState = after.DocumentState,
                    changed, verified = Verified, notified, waitedMs = waited, scans = scan,
                    total = added.Length, removedTotal = removed.Length,
                    truncated = added.Length > limit || removed.Length > limit,
                    rows = added.Take(limit).Select(Describe).ToArray(), removed = removed.Take(limit).ToArray() };
            }
        }
    }

    // The layout engine can round adjacent elements to opposite physical
    // pixels. Compare to the original row, never accumulate rounding errors.
    internal void CheckDraftPeers(Step step, Cell anchor, double dy = 0)
    {
        var line = lines.Single(l => l.Token == step.row);
        foreach (var peer in line.Cells)
        {
            if (peer == anchor) continue;
            foreach (var cell in peer.Duplicates ?? new[] { peer })
            {
                var info = cell.Element.Current;
                var box = info.BoundingRectangle;
                bool moved = dy != 0 && box.X == cell.Original.X && box.Size == cell.Original.Size &&
                    Math.Abs(box.Y - cell.Original.Y - dy) <= 1;
                if (info.IsOffscreen || info.IsPassword || info.IsEnabled != cell.Enabled || info.Name != cell.Name ||
                    (box != cell.Original && !moved) ||
                    !cell.Runtime.SequenceEqual(cell.Element.GetRuntimeId()))
                    throw new InvalidOperationException("Draft row changed during input.");
            }
        }
    }

    // Discover an exact label only for diagnostics. Never substitute a new
    // occurrence for a stale explicit row or key.
    internal string LocateDiagnostic(Step request, out Step located)
    {
        located = null;
        var candidates = lines.AsEnumerable();
        if (request.row != null)
        {
            candidates = lines.Where(l => l.Token == request.row);
            if (!candidates.Any()) return "row_changed";
        }
        var matches = (from l in candidates from c in l.Cells
            where c.Name == request.name && (request.key == null || request.key == c.Key)
            select new Step { op = request.op, row = l.Token, key = c.Key, name = request.name }).Take(2).ToArray();
        if (matches.Length == 0) return request.row == null ? "no_visible_match" : "cell_changed";
        if (matches.Length != 1) return "ambiguous_label";
        located = matches[0];
        return null;
    }

    internal Cell Resolve(Step step)
    {
        var line = lines.SingleOrDefault(l => l.Token == step.row);
        if (line == null) throw new InvalidOperationException("Row changed or disappeared. Read rows again.");
        var matches = line.Cells.Where(c => (step.key == null || c.Key == step.key) &&
            (step.name == null || c.Name == step.name) && (step.type == null || c.Type == step.type)).ToArray();
        if (matches.Length != 1) throw new InvalidOperationException("Expected one cell in this row. Specify its key.");
        var cell = matches[0];
        if (step.op != "draft" && step.op != "focusDraft" && step.expect != null && (cell.State ?? cell.Name) != step.expect)
            throw new InvalidOperationException("Cell text or state changed.");
        if (step.op != "read")
        {
            if (cell.Element == null) throw new InvalidOperationException("A fresh live row is required.");
            var live = cell.Element.Current;
            // A virtualized list can keep the same button object while replacing
            // the record next to it during a slow provider traversal.
            if (line.Cells.Any(c => c.Element.Current.IsPassword || c.Element.Current.Name != c.Name) ||
                !cell.Enabled || !live.IsEnabled || live.IsPassword || live.IsOffscreen || live.Name != cell.Name ||
                live.BoundingRectangle != cell.Original || !cell.Runtime.SequenceEqual(cell.Element.GetRuntimeId()))
                throw new InvalidOperationException("Target changed or unavailable. Read rows again.");
        }
        return cell;
    }
}
