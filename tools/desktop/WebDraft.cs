using System;
using System.Diagnostics;
using System.Linq;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using Endpoint = System.Windows.Automation.Text.TextPatternRangeEndpoint;
using Rect = System.Windows.Rect;
using Pixel = System.Drawing.Point;
using System.Windows.Automation;
using UI = System.Windows.Automation.AutomationElement;

internal static partial class Desktop
{
    // Chromium exposes an unadorned contenteditable as a Group with TextPattern.
    // Its accessibility SetValue changes innerText without firing DOM input events.
    static TextPattern ChromiumText(UI editor)
    {
        object pattern;
        if (editor.Current.FrameworkId != "Chrome" || !editor.TryGetCurrentPattern(TextPattern.Pattern, out pattern))
            return null;
        var text = (TextPattern)pattern;
        if (!Object.Equals(editor.GetCurrentPropertyValue(UI.IsPasswordProperty, true), false) ||
            !Object.Equals(text.DocumentRange.GetAttributeValue(TextPattern.IsReadOnlyAttribute), false))
            throw new InvalidOperationException("Cannot verify editable Chromium text.");
        return text;
    }

    [StructLayout(LayoutKind.Sequential)]
    struct GuiThreadInfo
    {
        internal int size, flags;
        internal IntPtr active, focus, capture, menu, move, caret;
        internal int left, top, right, bottom;
    }
    [DllImport("user32.dll")] static extern bool GetGUIThreadInfo(uint thread, ref GuiThreadInfo info);
    [DllImport("user32.dll")] static extern IntPtr GetAncestor(IntPtr h, uint flags);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern IntPtr SendMessageTimeout(IntPtr h, uint msg, IntPtr w, IntPtr l, uint flags, uint ms, out IntPtr result);

    static bool WindowClass(IntPtr h, string expected)
    {
        var name = new StringBuilder(64);
        return GetClassName(h, name, name.Capacity) != 0 && name.ToString() == expected;
    }

    // Only the versioned Chrome UIA shape with renderer HWND, frame and DOM IDs is
    // understood. Verify the HWND independently against the selected window and PID.
    internal static bool WebId(int[] id, bool generated)
    {
        return id != null && id.Length == 6 && id[0] == 42 && id[1] != 0 && id[2] == 4 && id[5] != 0 &&
            (generated ? id[3] == 0 && id[4] == 0 : id[3] > 0 && id[4] > 0);
    }

    // This is a point-in-time observation of the native input surface only.
    // Several DOM documents can share it. Never infer tab selection from focus.
    internal static string RendererPoint(IntPtr window, int pid, int[] id, System.Drawing.Point point)
    {
        if (window == IntPtr.Zero || !(WebId(id,false) || WebId(id,true))) return "unknown";
        var h = new IntPtr(id[1]);
        if (GetAncestor(h,2) != window || Pid(h) != pid || !WindowClass(h,"Chrome_RenderWidgetHostHWND"))
            return "unknown";
        if (!IsWindowVisible(h)) return "hidden";
        if (!IsWindowEnabled(h)) return "disabled";
        var relation = Vision.ChildPoint(window,h,point);
        return relation == "self" ? "renderer_hit" : relation == "other_child" ? "other_child" :
            relation == "other_top" ? "covered" : "unknown";
    }

    internal sealed class NativeFocusInfo
    {
        public string relation, reason;
        public bool active, busy, sameProcess, sameThread, sameRoot, enabled, visible, accepted;
        public bool caretInRenderer, caretInWidget;
    }

    // Chromium's LegacyRenderWidgetHostHWND forwards WM_KEYFIRST..WM_KEYLAST
    // to its own direct parent. No sibling view or other child is equivalent.
    internal static string FocusRelation(IntPtr window, IntPtr widget, IntPtr renderer, IntPtr focus)
    {
        if (focus == IntPtr.Zero) return "none";
        if (focus == widget) return "widget";
        if (focus == renderer) return "renderer";
        if (focus == window) return "root";
        if (GetAncestor(focus, 2) != window) return "outside";
        if (WindowClass(focus, "Chrome_RenderWidgetHostHWND")) return "other_renderer";
        if (GetAncestor(focus, 1) == renderer) return "renderer_child";
        if (WindowClass(focus, "Chrome_WidgetWin_0") || WindowClass(focus, "Chrome_WidgetWin_1")) return "other_widget";
        return GetAncestor(focus, 1) == widget ? "widget_child" : "other_child";
    }

    internal static string FocusFailure(NativeFocusInfo info)
    {
        if (!info.active) return "native_active";
        if (info.busy) return "native_busy";
        if (info.relation != "widget" && info.relation != "renderer")
            return "native_focus_" + info.relation;
        if (!info.sameRoot || !info.sameProcess || !info.sameThread) return "native_focus_owner";
        if (!info.visible || !info.enabled) return "native_focus_unavailable";
        return null;
    }

    internal static IntPtr WebFocus(IntPtr window, int pid, IntPtr renderer,
        Action<string> stage = null, NativeFocusInfo report = null, IntPtr expected = default(IntPtr))
    {
        var widget = GetAncestor(renderer, 1); // GA_PARENT
        var gui = new GuiThreadInfo { size = Marshal.SizeOf(typeof(GuiThreadInfo)) };
        int owner, parentOwner;
        uint thread = GetWindowThreadProcessId(renderer, out owner);
        var info = report ?? new NativeFocusInfo();
        if (thread == 0 || owner != pid || widget == IntPtr.Zero ||
            GetWindowThreadProcessId(widget, out parentOwner) != thread || parentOwner != pid ||
            GetAncestor(renderer, 2) != window || !IsWindowEnabled(widget) ||
            !WindowClass(renderer, "Chrome_RenderWidgetHostHWND") || !WindowClass(widget, "Chrome_WidgetWin_1"))
            info.reason = "native_widget";
        else if (!IsWindowVisible(renderer)) info.reason = "renderer_hidden";
        else if (!IsWindowEnabled(renderer)) info.reason = "renderer_disabled";
        else if (!GetGUIThreadInfo(thread, ref gui)) info.reason = "native_thread";
        else
        {
            info.active = gui.active == window;
            info.busy = gui.capture != IntPtr.Zero || gui.menu != IntPtr.Zero || gui.move != IntPtr.Zero;
            info.relation = FocusRelation(window, widget, renderer, gui.focus);
            info.caretInRenderer = gui.caret == renderer;
            info.caretInWidget = gui.caret == widget;
            if (gui.focus != IntPtr.Zero)
            {
                int focusOwner;
                info.sameThread = GetWindowThreadProcessId(gui.focus, out focusOwner) == thread;
                info.sameProcess = focusOwner == pid;
                info.sameRoot = GetAncestor(gui.focus, 2) == window;
                info.visible = IsWindowVisible(gui.focus);
                info.enabled = IsWindowEnabled(gui.focus);
            }
            info.reason = FocusFailure(info);
            if (info.reason == null && expected != IntPtr.Zero && gui.focus != expected) info.reason = "native_focus_changed";
        }
        info.accepted = info.reason == null;
        if (report != null) return info.accepted ? gui.focus : IntPtr.Zero;
        if (info.accepted) return gui.focus;
        if (stage != null) stage(info.reason);
        throw new InvalidOperationException("Chromium stage=" + info.reason + ". Focus unavailable.");
    }

    // CSS ::before can appear as actual text in both UIA and MSAA. The visible
    // anchor must be generated, not a DOM text node with identical wording. Allow
    // a sole zero-sized line break after it, never arbitrary whitespace or markup.
    static string EmptyWebText(UI editor, TextPattern pattern, Rows.Cell anchor, int[] id, bool focused)
    {
        var label = anchor.Name;
        int pid = editor.Current.ProcessId;
        var range = pattern.DocumentRange;
        var text = range.GetText(label.Length + 2);
        if (text != label && text != label + "\n")
            throw new InvalidOperationException("Cannot prove this editor is empty.");
        var nodes = editor.FindAll(TreeScope.Descendants, Automation.ControlViewCondition);
        int breaks = 0, placeholders = 0;
        foreach (UI node in nodes)
        {
            var rid = node.GetRuntimeId();
            var info = node.Current;
            if (info.ControlType == ControlType.Text && !info.IsPassword && info.ProcessId == pid &&
                Object.Equals(node.GetCurrentPropertyValue(UI.IsPasswordProperty, true), false))
            {
                if (WebId(rid, true) && rid[1] == id[1] && info.Name == label && !info.IsOffscreen &&
                    info.BoundingRectangle == anchor.Original &&
                    (focused || (anchor.Duplicates ?? new[] { anchor }).Any(c => c.Runtime.SequenceEqual(rid))))
                { placeholders++; continue; }
                if (WebId(rid, false) && rid.Take(5).SequenceEqual(id.Take(5)) && info.Name == "\n" &&
                    info.BoundingRectangle.IsEmpty && ++breaks == 1) continue;
            }
            throw new InvalidOperationException("Unrecognized content inside draft editor.");
        }
        if (placeholders != (anchor.Duplicates == null ? 1 : anchor.Duplicates.Length) || text.Length != label.Length + breaks)
            throw new InvalidOperationException("Missing generated placeholder. No draft written.");
        return text;
    }

    // Reflow can leave a single stale hit from a rear tab. Discard that
    // observation only. Never refocus, change the point, or retry a write.
    internal static void CheckWebLabel(IntPtr window, UI root, int pid, UI editor, Rows.Cell label, Func<UI> point)
    {
        var hit = point();
        if (StaleWebHit(window,pid,label,hit)) hit = point();
        Diagnostic prior = null;
        for (int pass=0; pass<2; pass++)
        {
            if (pass != 0) hit = point();
            UI enclosing;
            var report = new Diagnostic();
            var bound = BindPoint(pid,label,hit,true,report,out enclosing);
            if (bound == null || !bound.Runtime.SequenceEqual(label.Runtime) ||
                (enclosing != null && !SameEnclosing(editor,enclosing)) ||
                (prior != null && !prior.SameBinding(report)))
                throw new Vision.PointException(report.reason ?? "binding_changed","after_focus");
            prior = report;
        }
        if (!SameEnclosing(editor,DraftEditor(root,pid,label)))
            throw new Vision.PointException("editor_changed","after_focus");
    }

    // Chromium represents a DOM dialog as Window, even though it has no HWND.
    // Get the document from the hit renderer. Its full runtime ID and the
    // editor/leaf IDs must agree with the selected row and survive both requests.
    internal sealed class WebPrefix : PrefixBinding
    {
        internal readonly int[] Document, Field, Label;
        internal readonly Rect Bounds, LabelBounds;
        internal readonly IntPtr Receiver;

        internal WebPrefix(Rows.Cell anchor, Pixel point, int[] document, int[] field, Rect bounds, IntPtr receiver)
            : base(anchor.Name,point)
        {
            Document = document; Field = field; Label = anchor.Runtime;
            Bounds = bounds; LabelBounds = anchor.Original; Receiver = receiver;
        }
    }

    static UI PrefixDocument(IntPtr renderer, int pid, int[] label)
    {
        int[] id;
        var doc = Rows.DocumentHeader(renderer,pid,out id);
        if (!id.Take(5).SequenceEqual(label.Take(5)))
            throw new Vision.PointException("document_mismatch","prefix_guard");
        return doc;
    }

    static void CheckWebEnd(TextPattern pattern, string expected)
    {
        var range = pattern.DocumentRange;
        if (!Object.Equals(range.GetAttributeValue(TextPattern.IsReadOnlyAttribute),false) ||
            range.GetText(expected.Length+1) != expected)
            throw new Vision.PointException("prefix_value","prefix_guard");
        var selection = pattern.GetSelection();
        if (selection.Length != 1 || selection[0].CompareEndpoints(Endpoint.Start,selection[0],Endpoint.End) != 0)
            throw new Vision.PointException("selection_active","prefix_guard");
        // A Chromium paragraph can end at a structural boundary beyond the last
        // text position. Require both the complete prefix and an empty tail.
        var head = range.Clone();
        head.MoveEndpointByRange(Endpoint.End,selection[0],Endpoint.End);
        var tail = range.Clone();
        tail.MoveEndpointByRange(Endpoint.Start,selection[0],Endpoint.End);
        if (head.GetText(expected.Length+1) != expected || tail.GetText(1) != "")
            throw new Vision.PointException("caret_not_at_end","prefix_guard");
    }

    internal static object ResumeWebDraft(Target target, Rows live, Step selector, Rows.Cell anchor, Step step,
        Rows previous, WebPrefix prior, uint tick, Vision.Frame display, string scope, Action<Pixel> guard,
        Func<UI> focused, out Rows receipt)
    {
        receipt = null;
        bool read = step.op == "draftPrefix";
        var window = target.Handle;
        int pid = target.Owner;
        if (read != (prior == null) || anchor.Duplicates != null || anchor.Protected || anchor.Type != "Text" ||
            anchor.Name != step.expect || !WebId(anchor.Runtime,false) || anchor.Element.Current.FrameworkId != "Chrome")
            throw new Vision.PointException("plain_text_required","prefix_guard");
        var point = PrefixPoint(window,anchor,read ? (Pixel?)null : prior.Point);
        var renderer = new IntPtr(anchor.Runtime[1]);
        Action surface = () => {
            guard(point);
            if (RendererPoint(window,pid,anchor.Runtime,point) != "renderer_hit")
                throw new Vision.PointException("renderer_not_at_text","prefix_guard");
        };
        surface();
        var receiver = WebFocus(window,pid,renderer);
        var doc = PrefixDocument(renderer,pid,anchor.Runtime);
        var editor = DraftEditor(doc,pid,anchor);
        var field = editor.GetRuntimeId();
        var pattern = ChromiumText(editor);
        if (pattern == null || !WebId(field,false) || !field.Take(5).SequenceEqual(anchor.Runtime.Take(5)))
            throw new Vision.PointException("editor_document_mismatch","prefix_guard");
        var initial = prior ?? new WebPrefix(anchor,point,doc.GetRuntimeId(),field,editor.Current.BoundingRectangle,receiver);
        if (initial.Receiver != receiver || !initial.Document.SequenceEqual(doc.GetRuntimeId()) ||
            !initial.Field.SequenceEqual(field) || !initial.Label.SequenceEqual(anchor.Runtime) || initial.LabelBounds != anchor.Original)
            throw new Vision.PointException("prefix_identity_changed","prefix_guard");
        var bounds = initial.Bounds;
        int confirmed = step.expect.Length, checkedLength = confirmed;
        Func<bool> hasFocus = () => editor.Current.HasKeyboardFocus && SameEnclosing(editor,focused());
        Action<string> verify = expected => {
            surface();
            var now = editor.Current.BoundingRectangle;
            if (now != bounds && (confirmed <= checkedLength || !AccessibleEditor.VerticalGrowth(bounds,now) ||
                !AccessibleEditor.VerticalGrowth(initial.Bounds,now)))
                throw new Vision.PointException("bounds_changed","prefix_guard");
            CheckEditor(editor,pid,now,field);
            if (!hasFocus()) throw new Vision.PointException("editor_focus_changed","prefix_guard");
            var current = PrefixDocument(renderer,pid,anchor.Runtime);
            if (!initial.Document.SequenceEqual(current.GetRuntimeId()) || !current.Cached.BoundingRectangle.Contains(now) ||
                !new Rect(display.client[0],display.client[1],display.client[2],display.client[3]).Contains(now))
                throw new Vision.PointException("document_changed","prefix_guard");
            var nodes = editor.FindAll(TreeScope.Descendants,Automation.ControlViewCondition);
            if (nodes.Count != 1) throw new Vision.PointException("single_text_required","prefix_guard");
            var leaf = nodes[0];
            var info = leaf.Current;
            var box = info.BoundingRectangle;
            if (info.ControlType != ControlType.Text || info.FrameworkId != "Chrome" || UiaHitFailure(info,pid) != null ||
                !Object.Equals(leaf.GetCurrentPropertyValue(UI.IsPasswordProperty,true),false) ||
                !initial.Label.SequenceEqual(leaf.GetRuntimeId()) || !now.Contains(box) ||
                (confirmed == step.expect.Length && box != initial.LabelBounds) || info.Name != expected ||
                Rows.Sensitive.IsMatch(info.AutomationId ?? ""))
                throw new Vision.PointException("prefix_text_changed","prefix_guard");
            var label = new Rows.Cell { Element=leaf,Runtime=initial.Label,Type="Text",Name=expected,Bounds=box,Original=box };
            PrefixPoint(window,label,point);
            var hit = UI.FromPoint(new System.Windows.Point(point.X,point.Y));
            PrefixPoint(window,label,point);
            if (hit == null || UiaHitFailure(hit.Current,pid) != null ||
                !(SameEnclosing(hit,leaf) || SameEnclosing(hit,editor)) || !hit.Current.BoundingRectangle.Contains(point.X,point.Y))
                throw new Vision.PointException("prefix_hit_mismatch","prefix_guard");
            live.CheckDraftPeers(selector,anchor,now.Top-initial.Bounds.Top);
            CheckWebEnd(pattern,expected);
            WebFocus(window,pid,renderer,null,null,receiver);
            surface();
            bounds = now;
            checkedLength = confirmed;
        };
        verify(step.expect);
        live.Resolve(selector);
        if (read)
        {
            verify(step.expect);
            string id;
            receipt = Rows.PrefixReceipt(target.Token,step,initial,tick,out id,display);
            return new { verified=true,readOnly=true,caretAtEnd=true,via="Chromium",matchedUtf16=step.expect.Length,
                anchorPoint=new[] {point.X,point.Y},probes=2,scope,snapshot=id };
        }
        bool sent = false;
        string stage = "before_input";
        try
        {
            return WithWebChanges(editor,changed => TypeWebDraft(window,pid,renderer,receiver,step.text,step.expect,"Chromium",
                () => {
                    if (!sent && !previous.Matches(target.Token,step.snapshot))
                        throw new Vision.PointException("receipt_expired","prefix_guard");
                },hasFocus,limit=>pattern.DocumentRange.GetText(limit),changed,ref sent,s=>stage=s,
                step.expect.Length,verify,n=>confirmed=n));
        }
        catch (Exception ex)
        {
            if (!sent) throw;
            var failure = ex as Vision.PointException;
            throw new InvalidOperationException("Draft may be partial. Chromium stage=" + (failure == null ? stage : failure.Reason) +
                ", lastVerifiedUtf16="+confirmed+". Inspect before continuing. Do not replay.",ex);
        }
    }

    static object WithWebChanges(UI editor, Func<AutoResetEvent,object> write)
    {
        using (var changed = new AutoResetEvent(false))
        {
            AutomationEventHandler notify = (sender, args) => { try { changed.Set(); } catch (ObjectDisposedException) { } };
            Automation.AddAutomationEventHandler(TextPattern.TextChangedEvent, editor, TreeScope.Subtree, notify);
            try { return write(changed); }
            finally { Automation.RemoveAutomationEventHandler(TextPattern.TextChangedEvent, editor, notify); }
        }
    }

    internal static object WebDraft(IntPtr window, UI editor, TextPattern pattern, Rows.Cell anchor,
        string text, Action focus, Action<bool> check, Action<Rows.Cell,System.Windows.Rect> rebind, DraftProgress progress = null)
    {
        progress = progress ?? new DraftProgress();
        var id = editor.GetRuntimeId();
        int pid = editor.Current.ProcessId;
        if (!WebId(id, false)) throw new InvalidOperationException("Unknown Chromium editor identity.");
        check(false);
        var before = editor.Current.BoundingRectangle;
        bool alreadyFocused = editor.Current.HasKeyboardFocus;
        string previous = EmptyWebText(editor, pattern, anchor, id, false);
        focus();
        progress.Phase = "after_focus";
        var after = editor.Current.BoundingRectangle;
        if (after != before && (alreadyFocused || anchor.Duplicates != null))
            throw new InvalidOperationException("Unexpected editor layout change.");
        // Chromium can recreate a generated label on focus even without resizing.
        anchor = AccessibleEditor.ExpandedLabel(editor,id,anchor,before,after,s=>{});
        progress.Expanded = before != after;
        rebind(anchor,after);
        check(true);
        var renderer = new IntPtr(id[1]);
        var receiver = WebFocus(window, pid, renderer);
        if (text == null)
        {
            var selection = pattern.GetSelection();
            if (selection.Length != 1 || selection[0].CompareEndpoints(Endpoint.Start,selection[0],Endpoint.End) != 0 ||
                EmptyWebText(editor,pattern,anchor,id,true) != previous)
                throw new InvalidOperationException("Cannot confirm an empty Chromium editor and collapsed caret.");
            check(true);
            WebFocus(window,pid,renderer,null,null,receiver);
            return new { verified=true, focused=true, alreadyFocused, expanded=before!=after, empty=true,
                via="Chromium", nativeFocus=receiver==renderer ? "renderer" : "widget", written=false, submitted=false,
                editorRect=new[] { after.X,after.Y,after.Width,after.Height } };
        }
        try
        {
            return WithWebChanges(editor,changed => {
                if (EmptyWebText(editor, pattern, anchor, id, true) != previous)
                    throw new InvalidOperationException("Editor changed on focus.");
                int confirmed = 0;
                return TypeWebDraft(window, pid, renderer, receiver, text, previous, "Chromium", () => {
                    check(true);
                    var selection = pattern.GetSelection();
                    if (selection.Length != 1 || selection[0].CompareEndpoints(Endpoint.Start, selection[0], Endpoint.End) != 0)
                        throw new InvalidOperationException("Expected one collapsed caret.");
                    var range = pattern.DocumentRange;
                    // Chromium may place the caret at the end of a text run
                    // before a structural paragraph boundary in DocumentRange.
                    if (confirmed > 0 && selection[0].CompareEndpoints(Endpoint.End, range, Endpoint.End) != 0)
                    {
                        var beforeCaret = range.Clone();
                        beforeCaret.MoveEndpointByRange(Endpoint.End,selection[0],Endpoint.End);
                        if (beforeCaret.GetText(confirmed+1).Length != confirmed)
                            throw new InvalidOperationException("Draft caret moved.");
                    }
                    if (!Object.Equals(range.GetAttributeValue(TextPattern.IsReadOnlyAttribute), false))
                        throw new InvalidOperationException("Draft became read-only.");
                }, () => editor.Current.HasKeyboardFocus, limit => pattern.DocumentRange.GetText(limit), changed, ref progress.Sent,
                    confirmed: length => confirmed = length);
            });
        }
        catch (Exception failure)
        {
            if (progress.Sent) throw new InvalidOperationException("Draft may be partial. Inspect before continuing. Do not replay.", failure);
            throw;
        }
    }

    // Both Chromium providers use the same one-shot writer. A notification only wakes
    // the reader. Never infer delivery from the event, or normalize the final value.
    static object TypeWebDraft(IntPtr window, int pid, IntPtr renderer, IntPtr receiver, string text, string previous,
        string via, Action check, Func<bool> focused, Func<int, string> read, AutoResetEvent changed, ref bool sent,
        Action<string> stage = null, int start = 0, Action<string> checkEnd = null,
        Action<int> confirmed = null, Action<string,string,bool> timedOut = null)
    {
        var timer = new Stopwatch();
        for (int i = start; i < text.Length; )
        {
            changed.Reset();
            check();
            if (checkEnd != null) checkEnd(previous);
            if (read(previous.Length + 1) != previous) throw new InvalidOperationException("Draft changed before input.");
            int end = i + (Char.IsHighSurrogate(text[i]) ? 2 : 1);
            for (; i < end; i++)
            {
                if (!focused()) throw new InvalidOperationException("Editor focus changed.");
                WebFocus(window, pid, renderer, stage, null, receiver);
                IntPtr result;
                if (stage != null) stage("character_delivery");
                sent = true;
                if (SendMessageTimeout(receiver, 0x102, new IntPtr(text[i]), new IntPtr(1), 0x23, 300, out result) == IntPtr.Zero)
                    throw new TimeoutException();
            }
            string expected = text.Substring(0, end);
            bool notified = false;
            timer.Restart();
            while (true)
            {
                var actual = read(Math.Max(previous.Length, end) + 1);
                if (actual != previous && (actual == expected || (end < text.Length && text[end-1] == ' ' &&
                    actual == expected.Substring(0, end-1) + "\u00a0"))) { previous = actual; break; }
                int remaining = 800 - (int)timer.ElapsedMilliseconds;
                if (actual != previous || remaining <= 0)
                {
                    if (stage != null) stage(actual == previous ? "readback_timeout" : "prefix_mismatch");
                    if (actual == previous && timedOut != null) timedOut(previous, expected, notified);
                    throw new InvalidOperationException("Draft prefix unconfirmed.");
                }
                notified |= changed.WaitOne(remaining);
            }
            if (confirmed != null) confirmed(end);
        }
        check();
        if (checkEnd != null) checkEnd(text);
        var value = read(text.Length + 1);
        if (!focused() || WebFocus(window, pid, renderer, stage, null, receiver) != receiver || previous != text || value != text)
            throw new InvalidOperationException("Draft changed after input.");
        return new { sent = "draft", via, verified = true, value, submitted = false };
    }
}
