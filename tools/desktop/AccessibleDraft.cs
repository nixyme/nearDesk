// Older Chromium builds expose contenteditable as a non-focusable UIA Custom.
// Bind the UIA placeholder to Chromium's other accessibility provider (MSAA/IA2).
// No remote debugging port, script injection or changes to the target process.
using System;
using System.Linq;
using System.Runtime.InteropServices;
using System.Threading;
using System.Windows;
using System.Windows.Automation;
using Acc = Accessibility.IAccessible;
using Pixel = System.Drawing.Point;
using UI = System.Windows.Automation.AutomationElement;

internal sealed partial class Rows
{
    Desktop.PrefixBinding resume;
    string resumeRow, resumeKey;
    uint resumeInput;

    internal static Rows PrefixReceipt(string window, Step step, Desktop.PrefixBinding binding, uint input, out string id,
        Vision.Frame display = null)
    {
        var receipt = new Rows(window) { resume = binding, resumeRow = step.row, resumeKey = step.key,
            resumeInput = input, frame = display };
        receipt.age.Start();
        id = receipt.snapshot;
        return receipt;
    }

    internal void DiscardPrefix() { resume = null; }
    internal Desktop.PrefixBinding TakePrefix(string target, Step step, uint input)
    {
        var prior = resume;
        resume = null;
        if (prior == null || !Matches(target, step.snapshot) || input != resumeInput || resumeRow != step.row ||
            resumeKey != step.key || !prior.Matches(step.expect))
            throw new InvalidOperationException("Prefix receipt expired, changed or spent. No input sent.");
        return prior;
    }
}

internal static partial class Desktop
{
    [DllImport("oleacc.dll")] static extern int AccessibleObjectFromWindow(IntPtr hwnd, uint objectId,
        ref Guid iid, [MarshalAs(UnmanagedType.Interface)] out Acc obj);

    [DllImport("oleacc.dll")] static extern int AccessibleObjectFromPoint(System.Drawing.Point point,
        [MarshalAs(UnmanagedType.Interface)] out Acc obj, [MarshalAs(UnmanagedType.Struct)] out object child);

    // Only the object actually exposed at the screen point may pick a renderer.
    // An overlapping, background renderer's own accHitTest would also succeed.
    internal static Acc ScreenObject(System.Drawing.Point point)
    {
        Acc node;
        object child;
        if (AccessibleObjectFromPoint(point, out node, out child) != 0 || node == null || !(child is int)) return null;
        return (int)child == 0 ? node : node.get_accChild(child) as Acc;
    }

    // Expose independent checks without leaking a PID, handle, class or text.
    // Never query the accessibility state of an unverified window.
    internal static string NativeWindowFailure(IntPtr window, int pid, IntPtr h)
    {
        if (h == IntPtr.Zero || Pid(h) <= 0) return "native_window_gone";
        if (GetAncestor(h, 2) != window) return "native_other_root";
        if (Pid(h) != pid) return "native_other_process";
        if (!IsWindowVisible(h)) return "native_hidden";
        if (!IsWindowEnabled(h)) return "native_disabled";
        if (WindowClass(h, "Chrome_RenderWidgetHostHWND")) return null;
        return WindowClass(h, "Chrome_WidgetWin_1") ? "native_widget_proxy" : "native_not_renderer";
    }

    internal static string NativeStateFailure(int state)
    {
        return (state & 0x20000000) != 0 ? "native_protected" : (state & 1) != 0 ? "native_unavailable" :
            (state & 0x8000) != 0 ? "native_invisible" : (state & 0x10000) != 0 ? "native_offscreen" : null;
    }

    // Two UIA proxies may assign different runtime IDs to the same Chromium
    // node. Bind both native hits to one label or one verified empty editor.
    internal static Rows.Cell ProxyPoint(IntPtr window, int pid, Rows.Cell anchor, UI hit,
        bool editor, Diagnostic report, Acc screen, string known = null, Pixel? at = null)
    {
        report.stage = "native_point";
        if (hit == null) { report.Stop("uia_no_hit"); return null; }
        var info = hit.Current;
        var point = at ?? Center(anchor);
        report.anchorPoint = new[] { point.X, point.Y };
        report.hitType = info.ControlType.ProgrammaticName.Replace("ControlType.", "");
        var blocked = UiaHitFailure(info, pid);
        if (blocked != null) { report.Stop(blocked); return null; }
        if (!info.BoundingRectangle.Contains(point.X, point.Y)) { report.Stop("uia_point_outside"); return null; }
        if (known != null && (Rows.Sensitive.IsMatch(info.Name ?? "") || Rows.Sensitive.IsMatch(info.AutomationId ?? "")))
        { report.Stop("uia_protected"); return null; }
        if (info.ControlType != ControlType.Text && !(editor && EditorType(info.ControlType)))
        { report.Stop("uia_type_mismatch"); return null; }
        report.sameName = info.Name == anchor.Name;
        report.sameRect = info.BoundingRectangle == anchor.Original;
        bool mismatch = info.ControlType == ControlType.Text && !(report.sameName && report.sameRect);
        if (info.ControlType != ControlType.Text)
        {
            if (Rows.Sensitive.IsMatch(info.Name ?? "") || Rows.Sensitive.IsMatch(info.AutomationId ?? ""))
            { report.Stop("uia_protected"); return null; }
            if (!info.BoundingRectangle.Contains(anchor.Bounds)) { report.Stop("container_bounds_mismatch"); return null; }
        }
        // Keep label failure independent of renderer provenance. Compare only
        // the hit and matching visible anchors, without enumerating renderers.
        report.rendererComparison = "native_unavailable";
        if (screen == null) { report.Stop(mismatch ? "label_mismatch" : "native_point_unavailable"); return null; }
        IntPtr h;
        int id;
        try { id = AccessibleEditor.NativeIdentity(screen, out h); }
        catch (Exception) { report.Stop(mismatch ? "label_mismatch" : "native_identity_unavailable"); return null; }
        var failure = NativeWindowFailure(window,pid,h) ?? NativeStateFailure((int)screen.get_accState(0));
        if (failure != null)
        {
            report.rendererComparison = failure;
            int owner = Pid(h);
            bool sameRoot = GetAncestor(h,2) == window;
            report.native = new { sameRoot, sameProcess = owner == pid, visible = IsWindowVisible(h),
                enabled = IsWindowEnabled(h), renderer = WindowClass(h,"Chrome_RenderWidgetHostHWND"),
                widget = WindowClass(h,"Chrome_WidgetWin_1"), hit = Vision.ChildPoint(window,h,point),
                process = sameRoot && owner > 0 && owner != pid ?
                    CropProcessInfo(new Target { Handle=window, Owner=pid, Started=OwnerStart(pid) },owner) : null };
            report.Stop(mismatch ? "label_mismatch" : failure);
            return null;
        }
        report.rendererComparison = "hit_unavailable";
        var uia = AccessibleEditor.AncestorRenderer(hit, pid, new RendererInfo());
        if (uia != IntPtr.Zero && uia != h)
        {
            report.rendererComparison = "hit_mismatch";
            report.Stop(mismatch ? "label_mismatch" : "hit_renderer_mismatch");
            return null;
        }
        report.rendererComparison = "anchor_unavailable";
        Rows.Cell chosen = null;
        foreach (var part in anchor.Duplicates ?? new[] { anchor })
        {
            if (part.Type != "Text" || part.Name != anchor.Name || part.Original != anchor.Original ||
                !part.Runtime.SequenceEqual(part.Element.GetRuntimeId())) continue;
            var leaf = part.Element.Current;
            if (leaf.IsPassword || leaf.IsOffscreen || !leaf.IsEnabled || leaf.ProcessId != pid || leaf.Name != part.Name ||
                leaf.BoundingRectangle != part.Original) continue;
            var owner = AccessibleEditor.AncestorRenderer(part.Element, pid, new RendererInfo());
            if (owner == IntPtr.Zero) continue;
            if (owner != h) { report.rendererComparison = "anchor_mismatch"; continue; }
            chosen = part;
            report.sameRenderer = true;
            report.rendererComparison = uia == h ? "matched" : "matched_native_only";
            break;
        }
        if (mismatch) { report.Stop("label_mismatch"); return null; }
        if (chosen == null)
        {
            report.Stop(report.rendererComparison == "anchor_mismatch" ? "anchor_renderer_mismatch" : "anchor_renderer_unavailable");
            return null;
        }
        if (editor)
        {
            report.stage = "ia2";
            var candidate = AccessibleEditor.Probe(window, pid, anchor, chosen, null, screen, info.BoundingRectangle, known, point);
            report.renderer = candidate.Info;
            report.reason = candidate.Reason;
            if (!candidate.Ready) return null;
            report.NativeEditor = candidate;
            report.candidates = 1;
        }
        else
        {
            Acc document;
            RendererAt(window, pid, point, out document, null, h);
            var inside = document.accHitTest(point.X, point.Y) as Acc;
            IntPtr owner;
            if (inside == null || AccessibleEditor.NativeIdentity(inside, out owner) != id || owner != h ||
                ((int)inside.get_accState(0) & 0x20018001) != 0 || (int)inside.get_accRole(0) != 41 ||
                (int)screen.get_accRole(0) != 41 || Location(inside) != anchor.Original || Location(screen) != anchor.Original ||
                inside.get_accName(0) != anchor.Name || screen.get_accName(0) != anchor.Name)
            { report.Stop("native_label_mismatch"); return null; }
            report.NativeId = id;
        }
        report.nativeMatched = true;
        report.NativeWindow = h;
        report.binding = editor ? "ia2_editor" : "ia2_label";
        report.pointMatched = true;
        return chosen;
    }

    [ComImport, Guid("6d5140c1-7436-11ce-8034-00aa006009fa"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface Services
    {
        [PreserveSig] int QueryService(ref Guid service, ref Guid iid, [MarshalAs(UnmanagedType.Interface)] out object obj);
    }

    // Preserve the slot order in IAccessible2 and IAccessibleText.idl. Only read
    // state, identity and caret metadata, never the document's text or URL.
    [ComImport, Guid("e89f726e-c4f4-4c19-bb19-b647d7fa8478"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface Node2
    {
        void _VtblGap1_32(); // IDispatch, IAccessible, then nRelations through groupPosition
        [PreserveSig] int States(out int flags);
        void _VtblGap2_5();
        [PreserveSig] int Id(out int id);
        [PreserveSig] int Window(out IntPtr handle);
    }

    [ComImport, Guid("24fd2ffb-3aad-4a08-8335-a3ad89c0fb4b"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface Text2
    {
        void _VtblGap1_1();
        [PreserveSig] int Attributes(int offset, out int start, out int end, [MarshalAs(UnmanagedType.BStr)] out string value);
        [PreserveSig] int Caret(out int offset);
        void _VtblGap2_1();
        [PreserveSig] int Selections(out int count);
    }

    static T Service<T>(Acc node) where T : class
    {
        var service = node as Services;
        var acc = typeof(Acc).GUID;
        var iid = typeof(T).GUID;
        object obj;
        if (service == null || service.QueryService(ref acc, ref iid, out obj) != 0 || !(obj is T))
            throw new InvalidOperationException("IAccessible2 unavailable.");
        return (T)obj;
    }

    static Rect Location(Acc node)
    {
        int x, y, w, h;
        node.accLocation(out x, out y, out w, out h, 0);
        return new Rect(x, y, w, h);
    }

    internal sealed class RendererInfo
    {
        public int native, sameProcess, visible, widget, msaa, contains, unavailable, outside;
        public bool clipped, documentProxy, uiaRenderAncestor, ia2, editable, layout, empty;
        public bool standardTop, directWidget, anchorMatched, pointMatched;
        public double[] editorRect;
        public bool? focused;
        public NativeFocusInfo nativeFocus;
    }

    static IntPtr RendererAt(IntPtr window, int pid, System.Drawing.Point point, out Acc document,
        RendererInfo info = null, IntPtr required = default(IntPtr))
    {
        info = info ?? new RendererInfo();
        info.standardTop = WindowClass(window, "Chrome_WidgetWin_1");
        Acc result = null;
        IntPtr renderer = IntPtr.Zero;
        EnumChildWindows(window, (h, unused) => {
            if (!WindowClass(h, "Chrome_RenderWidgetHostHWND")) return true;
            info.native++;
            if (Pid(h) != pid || GetAncestor(h, 2) != window) return true;
            info.sameProcess++;
            if (!IsWindowVisible(h)) return true;
            info.visible++;
            if (WindowClass(GetAncestor(h, 1), "Chrome_WidgetWin_1")) info.widget++;
            try
            {
                var iid = typeof(Acc).GUID;
                Acc root;
                if (AccessibleObjectFromWindow(h, unchecked((uint)-4), ref iid, out root) != 0 || root == null)
                { info.unavailable++; return true; }
                info.msaa++;
                if (!Location(root).Contains(point.X, point.Y)) { info.outside++; return true; }
                info.contains++;
                if (required != IntPtr.Zero && required != h) return true;
                info.anchorMatched = required == h;
                info.directWidget = GetAncestor(h, 1) == window;
                renderer = h;
                result = root;
                return true;
            }
            catch (Exception) { info.unavailable++; return true; }
        }, IntPtr.Zero);
        if (result == null || (required == IntPtr.Zero && (info.unavailable != 0 || info.contains != 1)))
            throw new InvalidOperationException("No unique visible Chromium renderer.");
        document = result;
        return renderer;
    }

    internal sealed class AccessibleEditor
    {
        const int Focused = 4, Focusable = 0x100000, Editable = 8;
        const int UnsafeState = 0x20000000 | 0x10000 | 0x8000 | 0x40 | 1; // protected, offscreen, invisible, readonly, unavailable
        internal string Reason = "renderer_unavailable";
        internal readonly RendererInfo Info = new RendererInfo();
        internal bool Ready { get { return Reason == "ia2_candidate" || Reason == "prefix_verified"; } }
        Acc document, editor;
        IntPtr renderer;
        int identity;
        Rect bounds;
        Rows.Cell anchor;
        UI fieldElement;
        int[] fieldRuntime;
        string knownPrefix;
        Pixel hitPoint;

        internal static int NativeIdentity(Acc node, out IntPtr h)
        {
            var info = Service<Node2>(node);
            int id;
            if (info.Window(out h) != 0 || h == IntPtr.Zero || info.Id(out id) != 0 || id == 0)
                throw new InvalidOperationException("Unverified IA2 identity.");
            return id;
        }

        int Identity(Acc node)
        {
            IntPtr h;
            int id = NativeIdentity(node, out h);
            if (h != renderer) throw new InvalidOperationException("IA2 renderer changed.");
            return id;
        }

        static bool EditableNode(Acc node)
        {
            int state = (int)node.get_accState(0), flags;
            if ((state & UnsafeState) != 0) throw new InvalidOperationException("Protected or unavailable editor.");
            int role = (int)node.get_accRole(0);
            return (role == 20 || role == 42) && (state & Focusable) != 0 &&
                Service<Node2>(node).States(out flags) == 0 && (flags & Editable) != 0;
        }

        // Only accept one generated text run. A real draft with the exact same
        // wording, further runs, nested editors and embedded objects are rejected.
        void EmptyTree(Acc node, int depth, ref int labels, ref int breaks)
        {
            if (depth > 6 || ((int)node.get_accState(0) & UnsafeState) != 0) throw new InvalidOperationException();
            Identity(node);
            var box = Location(node);
            int role = (int)node.get_accRole(0);
            int count = node.accChildCount;
            if (role == 41 && count == 0 && box == anchor.Original && node.get_accName(0) == anchor.Name)
            {
                int start, end;
                string attrs;
                if (Service<Text2>(node).Attributes(0, out start, out end, out attrs) == 0 && start == 0 &&
                    end >= anchor.Name.Length && attrs != null && attrs.Split(';').Contains("auto-generated:true") && ++labels == 1) return;
            }
            if (role == 59 && count == 0 && box.Width == 0 && node.get_accName(0) == "\n" && ++breaks == 1) return;
            if (count < 1 || count > 2 || (depth > 0 && (role != 20 || EditableNode(node)))) throw new InvalidOperationException();
            for (int i = 1; i <= count; ++i) EmptyTree((Acc)node.get_accChild(i), depth+1, ref labels, ref breaks);
        }

        string Empty()
        {
            int labels = 0, breaks = 0;
            EmptyTree(editor, 0, ref labels, ref breaks);
            string value = editor.get_accValue(0);
            if (labels != 1 || value != anchor.Name + (breaks == 1 ? "\n" : ""))
                throw new InvalidOperationException("Expected an empty editor.");
            return value;
        }

        // Chromium exposes an embedded paragraph as one object in the editor's
        // Text2 model. The actual UTF-16 caret lives on the text run or paragraph.
        // Admit only a single plain, non-generated run and a collapsed end caret.
        bool EndCaret(Acc node, string expected)
        {
            var text = Service<Text2>(node);
            int count, offset;
            return text.Selections(out count) == 0 && count == 0 && text.Caret(out offset) == 0 && offset == expected.Length;
        }

        internal void CheckPrefix(string expected, Action<string> mark)
        {
            mark("prefix_identity");
            if (!EditableNode(editor) || Identity(editor) != identity || Location(editor) != bounds ||
                !HasFocus(mark)) throw new InvalidOperationException();
            mark("prefix_value");
            if (editor.get_accValue(0) != expected) throw new InvalidOperationException();
            mark("prefix_tree");
            Acc parent = editor;
            for (int depth = 0; depth < 6; depth++)
            {
                int count;
                if (parent.accChildCount != 1 || Service<Text2>(parent).Selections(out count) != 0 || count != 0)
                    throw new InvalidOperationException();
                var node = parent.get_accChild(1) as Acc;
                if (node == null || ((int)node.get_accState(0) & UnsafeState) != 0) throw new InvalidOperationException();
                Identity(node);
                int role = (int)node.get_accRole(0);
                if (role == 20 && !EditableNode(node)) { parent = node; continue; }
                if (role != 41 || node.accChildCount != 0 || node.get_accName(0) != expected) throw new InvalidOperationException();
                int start, end, selections;
                string attributes;
                var run = Service<Text2>(node);
                if (run.Attributes(0, out start, out end, out attributes) != 0 || start != 0 || attributes == null ||
                    attributes.Split(';').Contains("auto-generated:true") || run.Selections(out selections) != 0 || selections != 0)
                    throw new InvalidOperationException();
                mark("prefix_caret");
                if (!EndCaret(node, expected) && !EndCaret(parent, expected)) throw new InvalidOperationException();
                return;
            }
            throw new InvalidOperationException();
        }

        internal static IntPtr AncestorRenderer(UI ancestor, int pid, RendererInfo info)
        {
            for (int i = 0; ancestor != null && i < 32; ++i, ancestor = TreeWalker.ControlViewWalker.GetParent(ancestor))
            {
                var current = ancestor.Current;
                if (current.ProcessId != pid || current.IsPassword || current.ControlType == ControlType.Window) break;
                if (current.ControlType == ControlType.Document && current.FrameworkId == "Win32") info.documentProxy = true;
                var h = new IntPtr(current.NativeWindowHandle);
                if (current.FrameworkId == "Chrome" && current.ControlType == ControlType.Document)
                {
                    var id = ancestor.GetRuntimeId();
                    if (WebId(id, false)) h = new IntPtr(id[1]);
                }
                if (h != IntPtr.Zero && WindowClass(h, "Chrome_RenderWidgetHostHWND"))
                {
                    info.uiaRenderAncestor = true;
                    return h;
                }
            }
            return IntPtr.Zero;
        }

        internal bool SameHit(Rows.Cell cell, int pid)
        {
            return anchor.Runtime.SequenceEqual(cell.Runtime) && (!Info.anchorMatched || AncestorRenderer(cell.Element, pid, Info) == renderer);
        }

        internal bool SameEditor(AccessibleEditor other)
        {
            return other != null && Ready && other.Ready && renderer == other.renderer && identity == other.identity && bounds == other.bounds;
        }

        // Retain only the identities and a digest between requests. No live UIA
        // references, accessible names or draft text in the connection receipt.
        internal sealed class NativePrefix : PrefixBinding
        {
            readonly IntPtr renderer, receiver;
            readonly int document, editor;
            readonly int[] field, label;
            readonly Rect bounds, labelBounds;
            internal NativePrefix(AccessibleEditor source) : base(source.knownPrefix,source.hitPoint)
            {
                if (!source.Ready || source.knownPrefix == null || source.prefixReceiver == IntPtr.Zero)
                    throw new InvalidOperationException("Prefix focus unavailable.");
                renderer = source.renderer;
                receiver = source.prefixReceiver;
                document = source.Identity(source.document);
                editor = source.identity;
                field = source.fieldRuntime;
                label = source.anchor.Runtime;
                labelBounds = source.anchor.Original;
                bounds = source.bounds;
            }

            internal bool SamePrefixEditor(AccessibleEditor other)
            {
                return other != null && other.Ready && Matches(other.knownPrefix) && renderer == other.renderer &&
                    receiver == other.prefixReceiver && editor == other.identity && bounds == other.bounds &&
                    labelBounds == other.anchor.Original && Point == other.hitPoint &&
                    field.SequenceEqual(other.fieldRuntime) && label.SequenceEqual(other.anchor.Runtime) &&
                    document == other.Identity(other.document);
            }
        }

        IntPtr prefixReceiver;
        internal bool ReceivesPrefix(IntPtr h) { return h != IntPtr.Zero && prefixReceiver == h; }
        internal NativePrefix BindPrefix() { return new NativePrefix(this); }

        // The OS can return generated text while Chromium returns its paragraph.
        // Walk both paths to the same document. Require a single editable ancestor
        // on each path and compare its native identity, bounds and UIA layout.
        Acc FindEditor(Acc hit, int main, Rect? uiaHit)
        {
            Acc field = null;
            var p = hitPoint;
            bool layout = !uiaHit.HasValue || uiaHit.Value == anchor.Original;
            for (int depth = 0; depth < 32 && hit != null; depth++, hit = hit.accParent as Acc)
            {
                if (Identity(hit) == main) return layout ? field : null;
                if (field == null)
                {
                    var box = Location(hit);
                    if (!box.Contains(p.X, p.Y)) return null;
                    if (!layout && box == uiaHit.Value) layout = true;
                }
                if (!EditableNode(hit)) continue;
                if (field != null) return null;
                field = hit;
            }
            return null;
        }

        internal static AccessibleEditor Probe(IntPtr window, int pid, Rows.Cell anchor, Rows.Cell pointHit = null, UI enclosing = null,
            Acc screen = null, Rect? uiaHit = null, string known = null, Pixel? at = null)
        {
            var probe = new AccessibleEditor { anchor = anchor };
            try
            {
                if (pointHit != null)
                {
                    // The topmost UIA object, not duplicate ordering or HWND z-order, chooses the view.
                    probe.Reason = "ia2_point_mismatch";
                    if (!(anchor.Duplicates ?? new[] { anchor }).Contains(pointHit) || pointHit.Original != anchor.Original ||
                        pointHit.Name != anchor.Name || pointHit.Type != "Text") return probe;
                    probe.Info.pointMatched = true;
                    anchor = probe.anchor = pointHit;
                }
                if (anchor.Type != "Text" || anchor.Element.Current.ProcessId != pid) { probe.Reason = "ia2_anchor_type"; return probe; }
                probe.Info.clipped = anchor.Original != anchor.Bounds || anchor.Bounds.Width < 2 || anchor.Bounds.Height < 2;
                if (probe.Info.clipped) { probe.Reason = "ia2_anchor_clipped"; return probe; }
                var p = probe.hitPoint = at ?? Center(anchor);
                if (!anchor.Bounds.Contains(p.X,p.Y)) { probe.Reason = "ia2_point_outside"; return probe; }
                probe.Reason = "renderer_unavailable";
                var required = AncestorRenderer(anchor.Element, pid, probe.Info);
                probe.renderer = RendererAt(window, pid, p, out probe.document, probe.Info, required);
                if ((probe.Info.contains > 1 || enclosing != null) && !(probe.Info.pointMatched && probe.Info.anchorMatched))
                { probe.Reason = "renderer_ambiguous"; return probe; }
                probe.Reason = "ia2_unavailable";
                var hit = probe.document.accHitTest(p.X, p.Y) as Acc;
                int main = probe.Identity(probe.document);
                probe.Info.ia2 = true;
                probe.Reason = "ia2_no_unique_editor";
                probe.editor = probe.FindEditor(hit, main, null);
                if (probe.editor == null) return probe;
                probe.identity = probe.Identity(probe.editor);
                probe.bounds = Location(probe.editor);
                if (!probe.bounds.Contains(anchor.Bounds)) return probe;
                if (screen != null)
                {
                    probe.Reason = "native_editor_mismatch";
                    var field = probe.FindEditor(screen, main, uiaHit);
                    if (field == null || probe.Identity(field) != probe.identity || Location(field) != probe.bounds) return probe;
                }
                probe.Info.editable = true;
                probe.Reason = "ia2_layout_unverified";
                // The UIA and MSAA trees must agree on the enclosing field even
                // when the UIA proxy reports neither TextPattern nor keyboard focus.
                foreach (var part in pointHit != null ? new[] { pointHit } : anchor.Duplicates ?? new[] { anchor })
                {
                    var node = part.Element;
                    bool bound = false;
                    for (int depth = 0; node != null && depth < 16; depth++, node = TreeWalker.ControlViewWalker.GetParent(node))
                    {
                        var info = node.Current;
                        if (info.ProcessId != pid || info.IsPassword || info.IsOffscreen || !info.IsEnabled ||
                            info.ControlType == ControlType.Button || info.ControlType == ControlType.Hyperlink) return probe;
                        if (info.ControlType == ControlType.Document) break;
                        if (EditorType(info.ControlType) && info.BoundingRectangle == probe.bounds &&
                            ((bool)node.GetCurrentPropertyValue(UI.IsValuePatternAvailableProperty) ||
                             (bool)node.GetCurrentPropertyValue(UI.IsTextPatternAvailableProperty)))
                        {
                            if (enclosing != null && !node.GetRuntimeId().SequenceEqual(enclosing.GetRuntimeId()))
                            { probe.Reason = "editor_identity_mismatch"; return probe; }
                            if (Rows.Sensitive.IsMatch(info.Name ?? "") || Rows.Sensitive.IsMatch(info.AutomationId ?? "")) return probe;
                            probe.fieldElement = node;
                            probe.fieldRuntime = node.GetRuntimeId();
                            bound = true;
                            break;
                        }
                    }
                    if (!bound) return probe;
                }
                probe.Reason = "ia2_empty_unverified";
                probe.Info.layout = true;
                if (known == null)
                {
                    probe.Empty();
                    probe.Info.empty = true;
                }
                else
                {
                    probe.Reason = "prefix_label";
                    if (known != anchor.Name || screen == null) return probe;
                    probe.CheckPrefix(known, value => probe.Reason = value);
                    probe.knownPrefix = known;
                }
                probe.Info.editorRect = new[] { probe.bounds.X, probe.bounds.Y, probe.bounds.Width, probe.bounds.Height };
                probe.Info.focused = ((int)probe.editor.get_accState(0) & Focused) != 0;
                probe.Info.nativeFocus = new NativeFocusInfo();
                var receiver = WebFocus(window, pid, probe.renderer, null, probe.Info.nativeFocus);
                if (known != null)
                {
                    if (receiver == IntPtr.Zero) { probe.Reason = probe.Info.nativeFocus.reason; return probe; }
                    probe.prefixReceiver = receiver;
                }
                probe.Reason = known == null ? "ia2_candidate" : "prefix_verified";
            }
            catch (Exception)
            {
                var report = probe.Info;
                if (probe.Reason == "renderer_unavailable")
                    probe.Reason = report.native == 0 ? "no_renderer_hwnd" : report.sameProcess == 0 ? "renderer_process_mismatch" :
                        report.visible == 0 ? "renderer_hidden" : report.unavailable > 0 ? "renderer_msaa_unavailable" :
                        report.contains == 0 ? "renderer_outside_anchor" : report.uiaRenderAncestor && !report.anchorMatched ?
                        "renderer_ancestor_mismatch" : "renderer_ambiguous";
            }
            return probe;
        }

        bool HasFocus(Action<string> stage)
        {
            stage("focus_state");
            if (((int)editor.get_accState(0) & (UnsafeState | Focused)) != Focused) return false;
            stage("document_focus");
            var active = document.accFocus as Acc;
            if (active == null) return false;
            stage("focus_identity");
            return Identity(active) == identity;
        }

        internal static bool VerticalGrowth(Rect before, Rect next)
        {
            return next.X == before.X && next.Width == before.Width && next.Height > before.Height &&
                (next.Top == before.Top || next.Bottom == before.Bottom);
        }

        // Allow the original box or vertical expansion around a fixed edge.
        // Generated labels may be recreated. Search only under the original
        // field and rebind both native hits at the exact translated location.
        internal static Rows.Cell ExpandedLabel(UI fieldElement, int[] fieldRuntime, Rows.Cell anchor,
            Rect bounds, Rect next, Action<string> stage)
        {
            stage("expand_bounds");
            if (bounds != next && !VerticalGrowth(bounds,next)) throw new InvalidOperationException("Unexpected editor resize.");
            double dy = next.Top - bounds.Top;
            var box = anchor.Original;
            box.Offset(0, dy);
            stage("expand_anchor");
            if (!next.Contains(box) || fieldElement.Current.BoundingRectangle != next || fieldElement.Current.IsPassword ||
                !fieldRuntime.SequenceEqual(fieldElement.GetRuntimeId())) throw new InvalidOperationException("Expanded editor changed.");
            var labels = fieldElement.FindAll(TreeScope.Descendants, new AndCondition(
                new PropertyCondition(UI.ControlTypeProperty, ControlType.Text),
                new PropertyCondition(UI.IsPasswordProperty, false), new PropertyCondition(UI.IsOffscreenProperty, false),
                new PropertyCondition(UI.NameProperty, anchor.Name)));
            stage("expand_label");
            if (labels.Count != 1 || labels[0].Current.BoundingRectangle != box)
                throw new InvalidOperationException("No unique translated placeholder.");
            return new Rows.Cell { Element = labels[0], Type = anchor.Type, Runtime = labels[0].GetRuntimeId(),
                Name = anchor.Name, Original = box, Bounds = box };
        }

        double Reflow(Rect next, Func<Rows.Cell, Action<string>, AccessibleEditor> at, Action<string> stage, DraftProgress progress)
        {
            if (next == bounds) { progress.Expanded = false; return 0; }
            if (at == null) throw new InvalidOperationException();
            double dy = next.Top - bounds.Top;
            var moved = ExpandedLabel(fieldElement,fieldRuntime,anchor,bounds,next,stage);
            progress.Expanded = true;
            stage("expand_point");
            var current = at(moved, stage);
            stage("expand_identity");
            if (current == null || !current.Ready || current.identity != identity || current.renderer != renderer ||
                current.bounds != next || current.Identity(current.document) != Identity(document) ||
                !fieldRuntime.SequenceEqual(current.fieldRuntime) || current.Info.focused != true) throw new InvalidOperationException();
            anchor = moved;
            hitPoint = current.hitPoint;
            bounds = next;
            return dy;
        }

        // A soft wrap can grow a composer while leaving its bottom or top fixed.
        // Require a newly acknowledged character, the original point, and the
        // original editor in both providers. Never search a sibling or take focus.
        void CheckWrap(IntPtr window, int pid, Rect next, Rect initial, string expected, IntPtr receiver,
            Action guard, Action<double> peers, Action<string> mark)
        {
            mark("wrap_bounds");
            if (!VerticalGrowth(bounds,next) || !VerticalGrowth(initial,next) || !next.Contains(hitPoint.X,hitPoint.Y))
                throw new InvalidOperationException();
            var frame = Vision.Geometry(window);
            if (frame.client == null || !new Rect(frame.client[0],frame.client[1],frame.client[2],frame.client[3]).Contains(next))
                throw new InvalidOperationException();
            mark("wrap_field");
            var field = fieldElement.Current;
            if (field.ProcessId != pid || field.IsPassword || !field.IsEnabled || field.IsOffscreen ||
                field.BoundingRectangle != next || !fieldRuntime.SequenceEqual(fieldElement.GetRuntimeId()))
                throw new InvalidOperationException();
            mark("wrap_label");
            var text = fieldElement.FindAll(TreeScope.Descendants, new PropertyCondition(UI.ControlTypeProperty,ControlType.Text));
            if (text.Count != 1) throw new InvalidOperationException();
            var leaf = text[0].Current;
            var box = leaf.BoundingRectangle;
            if (leaf.IsPassword || leaf.IsOffscreen || !leaf.IsEnabled || leaf.ProcessId != pid ||
                (knownPrefix != null && !anchor.Runtime.SequenceEqual(text[0].GetRuntimeId())) ||
                leaf.Name != expected || !next.Contains(box) || !box.Contains(hitPoint.X,hitPoint.Y))
                throw new InvalidOperationException();
            var moved = new Rows.Cell { Type="Text", Element=text[0], Runtime=text[0].GetRuntimeId(),
                Original=box, Bounds=box, Name=expected };
            mark("wrap_hit");
            guard();
            PrefixPoint(window,moved,hitPoint);
            var hit = UI.FromPoint(new Point(hitPoint.X,hitPoint.Y));
            PrefixPoint(window,moved,hitPoint);
            var screen = ScreenObject(hitPoint);
            PrefixPoint(window,moved,hitPoint);
            var report = new Diagnostic();
            if (ProxyPoint(window,pid,moved,hit,true,report,screen,expected,hitPoint) == null)
                throw new Vision.PointException(report.reason ?? "unverified", "wrap_hit");
            var current = report.NativeEditor;
            mark("wrap_identity");
            if (!current.Ready || current.identity != identity || current.renderer != renderer || current.bounds != next ||
                current.prefixReceiver != receiver || current.Identity(current.document) != Identity(document) ||
                !fieldRuntime.SequenceEqual(current.fieldRuntime)) throw new InvalidOperationException();
            mark("wrap_peers");
            peers(next.Top-initial.Top);
            guard();
            PrefixPoint(window,moved,hitPoint);
            WebFocus(window,pid,renderer,mark,null,receiver);
            current.CheckPrefix(expected,mark);
            if (Location(editor) != next) throw new InvalidOperationException();
            bounds = next;
        }

        // A completed window message is not an edit receipt. Observe only the
        // already bound field, once, and never turn late evidence into success.
        string TimeoutEvidence(IntPtr window, int pid, IntPtr receiver, Action guard, string previous, string expected)
        {
            try
            {
                guard();
                var focus = new NativeFocusInfo();
                if (WebFocus(window,pid,renderer,null,focus,receiver) == IntPtr.Zero) return "native_changed";
                var active = document.accFocus as Acc;
                if (active == null || Identity(active) != identity || !EditableNode(active) ||
                    ((int)active.get_accState(0) & Focused) == 0) return "focus_changed";
                var field = fieldElement.Current;
                if (field.ProcessId != pid || field.IsPassword || !field.IsEnabled || field.IsOffscreen ||
                    !fieldRuntime.SequenceEqual(fieldElement.GetRuntimeId())) return "field_changed";
                if (Location(active) != bounds || field.BoundingRectangle != bounds) return "bounds_changed";
                Func<string,string> classify = value => value == previous ? "previous" : value == expected ? "expected" : "other";
                var valueState = classify(active.get_accValue(0));
                var label = anchor.Element.Current;
                var uia = label.ProcessId == pid && !label.IsPassword && label.IsEnabled && !label.IsOffscreen &&
                    anchor.Runtime.SequenceEqual(anchor.Element.GetRuntimeId()) && bounds.Contains(label.BoundingRectangle)
                    ? classify(label.Name) : "unavailable";
                guard();
                if (!HasFocus(s => {}) || WebFocus(window,pid,renderer,null,new NativeFocusInfo(),receiver) == IntPtr.Zero)
                    return "focus_changed";
                return "stable, focusedValue=" + valueState + ", uia=" + uia;
            }
            catch (Exception) { return "unavailable"; }
        }

        internal object Write(IntPtr window, int pid, string text, Action guard, Action recheck, Action<double> peers,
            Func<Rows.Cell, Action<string>, AccessibleEditor> at, DraftProgress progress = null)
        {
            if (!Ready) throw new InvalidOperationException("IA2 editor not verified. No input sent.");
            progress = progress ?? new DraftProgress();
            string stage = "events";
            string evidence = "";
            Action<string> mark = name => stage = name;
            int confirmed = knownPrefix == null ? 0 : knownPrefix.Length;
            if (knownPrefix != null && (text == null || text.Length <= confirmed || !text.StartsWith(knownPrefix, StringComparison.Ordinal)))
                throw new InvalidOperationException("Expected a confirmed prefix and the complete longer draft.");
            using (var changed = new AutoResetEvent(false))
            {
                AutomationPropertyChangedEventHandler notify = (s, a) => { try { changed.Set(); } catch (ObjectDisposedException) { } };
                UI root = null;
                try
                {
                    root = UI.FromHandle(renderer);
                    Automation.AddAutomationPropertyChangedEventHandler(root, TreeScope.Subtree, notify,
                        ValuePattern.ValueProperty, UI.NameProperty, UI.HasKeyboardFocusProperty, UI.BoundingRectangleProperty);
                    Action check = () => {
                        stage = "idle_or_window";
                        guard();
                        stage = "editor_identity";
                        if (!EditableNode(editor) || Identity(editor) != identity) throw new InvalidOperationException();
                    };
                    check();
                    stage = "bounds_before_focus";
                    if (Location(editor) != bounds) throw new InvalidOperationException();
                    stage = "empty_before_focus";
                    string previous = knownPrefix ?? Empty();
                    if (knownPrefix != null) CheckPrefix(previous, mark);
                    stage = "point_recheck";
                    recheck();
                    check();
                    bool alreadyFocused = HasFocus(mark);
                    if (!alreadyFocused && knownPrefix != null) throw new InvalidOperationException();
                    if (!alreadyFocused)
                    {
                        changed.Reset();
                        stage = "take_focus";
                        progress.Phase = "focus";
                        editor.accSelect(1, 0); // SELFLAG_TAKEFOCUS only
                        var timer = System.Diagnostics.Stopwatch.StartNew();
                        while (!HasFocus(mark))
                        {
                            int left = 900 - (int)timer.ElapsedMilliseconds;
                            if (left <= 0) throw new InvalidOperationException();
                            changed.WaitOne(left);
                            check();
                        }
                        // Allow focus-driven layout and accessibility updates to settle.
                        // Only read notifications, never repeat the focus action.
                        stage = "expand_unstable";
                        timer.Restart();
                        while (changed.WaitOne(100))
                            if (timer.ElapsedMilliseconds >= 900) throw new InvalidOperationException();
                        if (!HasFocus(mark)) throw new InvalidOperationException();
                    }
                    progress.Phase = "after_focus";
                    check();
                    stage = "bounds_after_focus";
                    var initial = bounds;
                    var next = Location(editor);
                    if (alreadyFocused && next != bounds) throw new InvalidOperationException();
                    bool expanded = next != bounds;
                    double dy = Reflow(next, at, mark, progress);
                    stage = "text_provider";
                    var pattern = Service<Text2>(editor);
                    var receiver = WebFocus(window, pid, renderer, mark, null, prefixReceiver);
                    int checkedLength = confirmed;
                    Action caret = () => {
                        check();
                        stage = "bounds_changed";
                        var now = Location(editor);
                        if (now != bounds)
                        {
                            if (confirmed <= checkedLength || text == null) throw new InvalidOperationException();
                            CheckWrap(window,pid,now,initial,text.Substring(0,confirmed),receiver,guard,peers,mark);
                        }
                        if (text != null && confirmed == text.Length && now != initial)
                        {
                            stage = "final_peers";
                            peers(now.Top - initial.Top);
                        }
                        checkedLength = confirmed;
                        if (!HasFocus(mark)) throw new InvalidOperationException();
                        int count, offset;
                        stage = "selection_query";
                        if (pattern.Selections(out count) != 0) throw new InvalidOperationException();
                        stage = "selection_active";
                        if (count != 0) throw new InvalidOperationException();
                        stage = "caret";
                        if (pattern.Caret(out offset) != 0 || offset < 0) throw new InvalidOperationException();
                    };
                    caret();
                    stage = "row_peers";
                    peers(dy);
                    stage = "empty_after_focus";
                    if (knownPrefix == null && Empty() != previous) throw new InvalidOperationException("Draft changed on focus.");
                    if (text == null)
                    {
                        caret();
                        WebFocus(window, pid, renderer, mark, null, receiver);
                        return new { verified = true, focused = true, alreadyFocused, expanded, empty = true,
                            nativeFocus = receiver == renderer ? "renderer" : "widget",
                            submitted = false, written = false, editorRect = new[] { bounds.X, bounds.Y, bounds.Width, bounds.Height } };
                    }
                    Action<string> endCheck = null;
                    if (knownPrefix != null) endCheck = expected => CheckPrefix(expected, mark);
                    return TypeWebDraft(window, pid, renderer, receiver, text, previous, "Chromium-IA2", caret,
                        () => HasFocus(mark), limit => { stage = "value_recheck"; return editor.get_accValue(0); }, changed, ref progress.Sent,
                        mark, confirmed, endCheck, length => confirmed = length, (old, expected, notified) => {
                            if (knownPrefix != null)
                                evidence = ", receiver=" + (receiver == renderer ? "renderer" : "widget") +
                                    ", notified=" + (notified ? "true" : "false") + ", binding=" +
                                    TimeoutEvidence(window,pid,receiver,guard,old,expected);
                        });
                }
                catch (Exception ex)
                {
                    var point = ex as Vision.PointException;
                    if (point != null) stage = point.Stage + ", reason=" + point.Reason;
                    throw new InvalidOperationException(progress.Sent ? "Draft may be partial. IA2 stage=" + stage + ", lastVerifiedUtf16=" +
                        confirmed + evidence + ". Inspect before continuing. Do not replay." :
                        "IA2 stage=" + stage + ". No draft written.", ex);
                }
                finally { if (root != null) Automation.RemoveAutomationPropertyChangedEventHandler(root, notify); }
            }
        }
    }
}
