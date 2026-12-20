using System;
using System.Collections.Generic;
using System.Linq;
using System.Text;
using System.Threading.Tasks;
using System.Windows;
using System.Windows.Automation;
using Pixel = System.Drawing.Point;
using UI = System.Windows.Automation.AutomationElement;

internal static partial class Desktop
{
    // Draft is deliberately a standalone operation. Never invoke placeholder text,
    // press Return, use the clipboard or fall back to typing into an arbitrary focus.
    internal static void ValidateDraft(Step step)
    {
        bool diagnostic = step.op == "editorInfo" || step.op == "hitInfo";
        bool focusOnly = step.op == "focusDraft";
        if ((!(diagnostic && step.row == null && step.key == null) &&
             (String.IsNullOrWhiteSpace(step.row) || String.IsNullOrWhiteSpace(step.key))) ||
            String.IsNullOrWhiteSpace(step.name) || step.name.Length > 180 || Rows.Sensitive.IsMatch(step.name) ||
            (diagnostic && step.row == null && !Vision.SafeLabel(step.name)) ||
            step.id != null || step.type != null || step.control != null || step.snapshot != null ||
            step.waitMs != null || step.minIdleSeconds != null || step.limit != null || step.offset != null ||
            (diagnostic ? step.text != null || step.expect != null : focusOnly ? step.text != null || step.expect != "" :
                step.op != "draft" || step.expect != "" || String.IsNullOrWhiteSpace(step.text) || step.text.Length > 1024 ||
                step.text.Any(c => Char.IsControl(c) || c == '\u2028' || c == '\u2029') || Rows.Sensitive.IsMatch(step.text)))
            throw new ArgumentException(diagnostic ? "Use the exact visible name, optionally with both row and key." :
                focusOnly ? "Use focusDraft alone with row, key, exact placeholder, empty expect and no text." :
                "Use draft alone with row, key, exact placeholder name, empty expect and non-sensitive single-line text (1-1024).");
        if (diagnostic || focusOnly) return;
        // Unpaired surrogates must not reach the native window as partial characters.
        try { new UnicodeEncoding(false, false, true).GetByteCount(step.text); }
        catch (EncoderFallbackException) { throw new ArgumentException("Invalid Unicode draft."); }
    }

    internal static void CheckEditor(UI editor, int pid, Rect bounds, int[] id)
    {
        var info = editor.Current;
        if (info.ProcessId != pid || !info.IsEnabled || info.IsOffscreen || info.IsPassword ||
            !Object.Equals(editor.GetCurrentPropertyValue(UI.IsPasswordProperty, true), false) ||
            !info.IsKeyboardFocusable || bounds.IsEmpty || bounds.Width < 1 || bounds.Height < 1 ||
            info.BoundingRectangle != bounds || !id.SequenceEqual(editor.GetRuntimeId()) ||
            Rows.Sensitive.IsMatch(info.Name ?? "") || Rows.Sensitive.IsMatch(info.AutomationId ?? ""))
            throw new InvalidOperationException("Editor changed, protected or unavailable.");
    }

    // Resolve only the ancestor chain of the verified visible placeholder. Matching a
    // sibling by distance could select a different form or a button in the same row.
    internal static UI DraftEditor(UI root, int pid, Rows.Cell anchor)
    {
        UI editor = null;
        var rootId = root.GetRuntimeId();
        foreach (var cell in anchor.Duplicates ?? new[] { anchor })
        {
            var node = cell.Element;
            if (node == null || node.Current.IsPassword || !cell.Runtime.SequenceEqual(node.GetRuntimeId()) ||
                node.Current.Name != cell.Name || node.Current.BoundingRectangle != cell.Original)
                throw new InvalidOperationException("Draft anchor changed.");
            UI match = null;
            int depth = 0;
            for (; node != null && !node.GetRuntimeId().SequenceEqual(rootId); node = TreeWalker.ControlViewWalker.GetParent(node))
            {
                var info = node.Current;
                if (++depth > 64 || info.ProcessId != pid || info.IsPassword || !info.IsEnabled ||
                    info.IsOffscreen || info.ControlType == ControlType.Button || info.ControlType == ControlType.Hyperlink)
                    throw new InvalidOperationException("Untrusted editor ancestry.");
                // Chromium also offers ValuePattern on the page itself (its URL).
                if (!EditorType(info.ControlType)) continue;
                if (!info.IsKeyboardFocusable || !info.BoundingRectangle.Contains(cell.Bounds)) continue;
                object value;
                bool web = ChromiumText(node) != null;
                if (info.ControlType == ControlType.Group && !web) continue;
                if (node.TryGetCurrentPattern(ValuePattern.Pattern, out value))
                {
                    if (((ValuePattern)value).Current.IsReadOnly) throw new InvalidOperationException("Editor is read-only.");
                }
                else if (!web) continue;
                if (match != null) throw new InvalidOperationException("Multiple enclosing editors.");
                match = node;
            }
            if (node == null || match == null || (editor != null && !editor.GetRuntimeId().SequenceEqual(match.GetRuntimeId())))
                throw new InvalidOperationException("No unique writable editor enclosing the placeholder.");
            editor = match;
        }
        return editor;
    }

    // Only the caller's own exactly verified text may leave the worker. A timeout,
    // readback mismatch or loss of focus must never cause a second write.
    internal static object FillDraft(string text, Action focus, Action<bool> check, Func<string> read,
        Action<string> write, Action wait)
    {
        check(false);
        if (read() != "") throw new InvalidOperationException("Editor is not empty. No draft written.");
        focus();
        check(true);
        if (read() != "") throw new InvalidOperationException("Editor changed on focus. No draft written.");
        check(true);
        if (read() != "") throw new InvalidOperationException("Editor no longer empty. No draft written.");
        try
        {
            write(text);
            check(true);
            string actual = read();
            if (actual != text)
            {
                wait();
                check(true);
                actual = read();
            }
            check(true);
            if (actual == text) return new { sent = "draft", via = "UIA", verified = true, value = actual, submitted = false };
        }
        catch (Exception) { throw new InvalidOperationException("Draft outcome unknown. Inspect before continuing. Do not replay."); }
        throw new InvalidOperationException("Draft readback did not match. Do not replay.");
    }

    static bool EditorType(ControlType type)
    {
        return type == ControlType.Group || type == ControlType.Edit || type == ControlType.Custom;
    }

    // Only return fixed metadata. Never expose name, ID, text, help, URLs or a provider error.
    static object EditorCapabilities(UI node, Rows.Cell anchor, int depth, bool sibling)
    {
        var info = node.Current;
        var id = node.GetRuntimeId();
        var type = info.ControlType;
        string provider = info.FrameworkId;
        if (provider != "Chrome" && provider != "WPF" && provider != "Win32" && provider != "WinForm" && provider != "XAML")
            provider = "other";
        return new { depth, sibling, type = type.ProgrammaticName.Replace("ControlType.", ""), provider,
            runtimeShape = WebId(id, false) ? "chromium_dom" : WebId(id, true) ? "chromium_generated" : "other",
            focusable = info.IsKeyboardFocusable, focused = info.HasKeyboardFocus,
            contains = info.BoundingRectangle.Contains(anchor.Bounds),
            value = (bool)node.GetCurrentPropertyValue(UI.IsValuePatternAvailableProperty),
            text = (bool)node.GetCurrentPropertyValue(UI.IsTextPatternAvailableProperty) };
    }

    internal sealed class Diagnostic
    {
        public bool readOnly = true, pointMatched;
        public bool? selected;
        public string row, key, stage, reason, hitType, binding;
        public string rendererComparison = "not_checked", recheckReason;
        public string anchorRenderer, hitRenderer, initialMismatch;
        public bool needsFreshRows;
        public object display;
        public int[] anchorPoint;
        public object native;
        internal int[] HitId;
        internal Rect? EditorBounds;
        public bool sameName, sameRect, sameRenderer, nativeMatched;
        internal IntPtr NativeWindow;
        internal int NativeId;
        internal AccessibleEditor NativeEditor;

        internal bool SameBinding(Diagnostic check)
        {
            return binding == check.binding && EditorBounds == check.EditorBounds && NativeWindow == check.NativeWindow && NativeId == check.NativeId &&
                (NativeEditor == null ? check.NativeEditor == null : NativeEditor.SameEditor(check.NativeEditor)) &&
                (HitId == null ? check.HitId == null : check.HitId != null && HitId.SequenceEqual(check.HitId));
        }
        public double[] rect;
        public int duplicates, candidates, overlappingSiblings;
        public RendererInfo renderer;
        public readonly List<object> chain = new List<object>(), adjacentEditors = new List<object>();

        internal Diagnostic Stop(string why)
        {
            reason = why;
            row = key = null;
            pointMatched = false;
            selected = null;
            renderer = null;
            candidates = 0;
            needsFreshRows = true;
            return this;
        }

        internal Vision.PointException Failure()
        {
            return new Vision.PointException((reason ?? "unverified") + ", rendererComparison=" + rendererComparison, stage);
        }
    }

    static string UiaHitFailure(UI.AutomationElementInformation info, int pid)
    {
        return info.ProcessId != pid ? "uia_other_process" : info.IsPassword ? "uia_protected" :
            !info.IsEnabled ? "uia_disabled" : info.IsOffscreen ? "uia_offscreen" : null;
    }

    // Generated text often has pointer-events:none. The accessibility hit may be
    // its own editor. Only accept a direct ancestor, and bind the exact same
    // editor again via UIA or IA2 before it can be used. No sibling or document.
    internal static Rows.Cell BindPoint(int pid, Rows.Cell anchor, UI hit, bool editor, Diagnostic report, out UI enclosing)
    {
        enclosing = null;
        if (hit == null) { report.Stop("uia_no_hit"); return null; }
        var info = hit.Current;
        var blocked = UiaHitFailure(info, pid);
        if (blocked != null) { report.Stop(blocked); return null; }
        report.hitType = info.ControlType.ProgrammaticName.Replace("ControlType.", "");
        var matched = MatchHit(pid, anchor, hit);
        if (matched != null)
        {
            report.binding = "label";
            report.pointMatched = true;
            // Chromium may alternate between ::before Text and its direct
            // editable Group at one pixel. Pin the same live field on BOTH
            // reads. Never infer it from coordinates or a sibling label.
            if (editor && info.ControlType == ControlType.Text && info.FrameworkId == "Chrome" &&
                matched.Type == "Text" && WebId(matched.Runtime,true) && matched.Runtime.SequenceEqual(hit.GetRuntimeId()))
            {
                var parent = TreeWalker.ControlViewWalker.GetParent(hit);
                if (BindGeneratedEditor(pid,matched,parent,report)) enclosing = parent;
            }
            return matched;
        }
        if (editor && EditorType(info.ControlType) && info.BoundingRectangle.Contains(anchor.Bounds))
        {
            var hitId = hit.GetRuntimeId();
            if (hitId == null || hitId.Length == 0) { report.Stop("uia_identity_unavailable"); return null; }
            foreach (var part in anchor.Duplicates ?? new[] { anchor })
            {
                if (part.Type != "Text" || part.Original != anchor.Original || part.Name != anchor.Name) continue;
                var leaf = part.Element.Current;
                if (leaf.ProcessId != pid || leaf.IsPassword || leaf.IsOffscreen || !leaf.IsEnabled ||
                    leaf.Name != part.Name || leaf.BoundingRectangle != part.Original ||
                    !part.Runtime.SequenceEqual(part.Element.GetRuntimeId())) continue;
                var parent = part.Element;
                bool inHit = false;
                for (int depth = 1; depth < 16; depth++)
                {
                    parent = TreeWalker.ControlViewWalker.GetParent(parent);
                    if (parent == null) break;
                    var p = parent.Current;
                    if (p.ProcessId != pid || !p.IsEnabled || p.IsOffscreen || p.IsPassword ||
                        !EditorType(p.ControlType) || !p.BoundingRectangle.Contains(anchor.Bounds)) break;
                    if (Rows.Sensitive.IsMatch(p.Name ?? "") || Rows.Sensitive.IsMatch(p.AutomationId ?? "")) break;
                    if (parent.GetRuntimeId().SequenceEqual(hitId))
                    {
                        if (p.BoundingRectangle != info.BoundingRectangle || p.ControlType != info.ControlType) break;
                        inHit = true;
                    }
                    bool field = (bool)parent.GetCurrentPropertyValue(UI.IsValuePatternAvailableProperty) ||
                        (bool)parent.GetCurrentPropertyValue(UI.IsTextPatternAvailableProperty);
                    if (!field) continue;
                    // A hit above the nearest candidate could be an overlay or page container.
                    if (!inHit) break;
                    if (matched != null && (!matched.Runtime.SequenceEqual(part.Runtime) || !SameEnclosing(enclosing,parent)))
                    { report.Stop("ambiguous_editor_hit"); return null; }
                    matched = part;
                    enclosing = parent;
                    break;
                }
            }
            if (matched != null)
            {
                if (SameEnclosing(enclosing,hit) && BindGeneratedEditor(pid,matched,enclosing,report)) return matched;
                report.HitId = hitId;
                report.binding = enclosing.GetRuntimeId().SequenceEqual(hitId) ? "enclosing_editor" : "editor_descendant";
                report.pointMatched = true;
                return matched;
            }
        }
        report.Stop(editor ? "ia2_point_mismatch" : "point_mismatch");
        return null;
    }

    static bool BindGeneratedEditor(int pid, Rows.Cell part, UI field, Diagnostic report)
    {
        if (field == null || !WebId(part.Runtime,true) || part.Element.Current.FrameworkId != "Chrome") return false;
        var id = field.GetRuntimeId();
        if (!WebId(id,false) || id[1] != part.Runtime[1]) return false;
        var info = field.Current;
        if (info.FrameworkId != "Chrome" || info.ControlType != ControlType.Group || !info.IsKeyboardFocusable ||
            UiaHitFailure(info,pid) != null || !info.BoundingRectangle.Contains(part.Original) ||
            !SameEnclosing(field,TreeWalker.ControlViewWalker.GetParent(part.Element)) || ChromiumText(field) == null) return false;
        CheckEditor(field,pid,info.BoundingRectangle,id);
        report.binding = "enclosing_editor";
        report.HitId = id;
        report.EditorBounds = info.BoundingRectangle;
        report.pointMatched = true;
        return true;
    }

    static Rows.Cell ResolvePoint(Target target, int pid, Rows.Cell anchor, UI hit, bool editor, Diagnostic report,
        out UI enclosing, System.Drawing.Point? pointer)
    {
        report.stage = "uia_binding";
        if (target != null && hit != null)
        {
            var point = Center(anchor);
            report.anchorRenderer = RendererPoint(target.Handle,pid,anchor.Runtime,point);
            if (UiaHitFailure(hit.Current,pid) == null)
                report.hitRenderer = RendererPoint(target.Handle,pid,hit.GetRuntimeId(),point);
        }
        var direct = BindPoint(pid, anchor, hit, editor, report, out enclosing);
        if (direct == null && report.anchorRenderer == "hidden" && anchor.Duplicates == null &&
            (report.reason == "ia2_point_mismatch" || report.reason == "point_mismatch"))
        {
            report.Stop("renderer_hidden");
            return null;
        }
        if (direct != null && target != null && direct.Element.Current.FrameworkId == "Chrome" &&
            (WebId(direct.Runtime,true) || WebId(direct.Runtime,false)))
        {
            report.anchorRenderer = RendererPoint(target.Handle,pid,direct.Runtime,Center(direct));
            if (report.anchorRenderer != "renderer_hit" && (report.anchorRenderer != "unknown" ||
                WindowClass(new IntPtr(direct.Runtime[1]),"Chrome_RenderWidgetHostHWND")))
            {
                report.Stop("renderer_" + report.anchorRenderer);
                return null;
            }
        }
        if (direct != null || target == null || hit == null ||
            (report.reason != "ia2_point_mismatch" && report.reason != "point_mismatch")) return direct;
        return NativePoint(target, anchor, hit, editor, report, pointer ?? Vision.Pointer());
    }

    // Only an initial read-only hit can be stale. Ask once more at the
    // identical point, only while the anchor's own native surface is on top.
    // The mismatched node itself never qualifies as a hit or authorizes input.
    internal static bool StaleWebHit(IntPtr window, int pid, Rows.Cell anchor, UI hit)
    {
        if (hit == null || anchor.Duplicates != null) return false;
        var info = hit.Current;
        if (UiaHitFailure(info,pid) != null || (info.ControlType != ControlType.Document && info.ControlType != ControlType.DataItem) ||
            info.FrameworkId != "Chrome" || anchor.Element.Current.FrameworkId != "Chrome") return false;
        var p = Center(anchor);
        if (Rows.Sensitive.IsMatch(info.Name ?? "") || Rows.Sensitive.IsMatch(info.AutomationId ?? "") ||
            RendererPoint(window,pid,anchor.Runtime,p) != "renderer_hit") return false;
        if (info.ControlType == ControlType.Document) return !info.BoundingRectangle.Contains(p.X,p.Y);
        return info.ControlType == ControlType.DataItem && anchor.Type != "DataItem" &&
            !anchor.Runtime.SequenceEqual(hit.GetRuntimeId());
    }

    static Rows.Cell NativePoint(Target target, Rows.Cell anchor, UI hit, bool editor, Diagnostic report,
        Pixel pointer, string prefix = null, Pixel? at = null)
    {
        target.CheckForeground();
        var point = at ?? Center(anchor);
        Vision.CheckPoint(target.Handle, point, pointer, "before_native");
        report.stage = "native_hit";
        Rows.Cell result;
        try
        {
            var native = ScreenObject(point);
            Vision.CheckPoint(target.Handle, point, pointer, "after_native");
            result = ProxyPoint(target.Handle, target.Owner, anchor, hit, editor, report, native, prefix, point);
        }
        catch (Vision.PointException) { throw; }
        catch (ElementNotAvailableException) { report.Stop("element_gone"); return null; }
        catch (Exception) { report.Stop("native_provider_unavailable"); return null; }
        target.CheckForeground();
        Vision.CheckPoint(target.Handle, point, pointer, "after_binding");
        return result;
    }

    static UI PointElement(Target target, Rows.Cell cell, Pixel pointer, Pixel? at = null)
    {
        var point = at ?? Center(cell);
        target.CheckForeground();
        Vision.CheckPoint(target.Handle, point, pointer, "before_uia");
        UI hit;
        try { hit = UI.FromPoint(new Point(point.X, point.Y)); }
        catch (ElementNotAvailableException) { throw new Vision.PointException("element_gone", "uia_hit"); }
        catch (Exception) { throw new Vision.PointException("uia_provider_unavailable", "uia_hit"); }
        Vision.CheckPoint(target.Handle, point, pointer, "after_uia");
        if (hit == null) throw new Vision.PointException("uia_no_hit", "uia_hit");
        return hit;
    }

    static bool? ItemSelected(UI node, int pid, Rows.Cell cell)
    {
        for (int depth = 0; depth < 4 && node != null; ++depth, node = TreeWalker.ControlViewWalker.GetParent(node))
        {
            var info = node.Current;
            if (info.ProcessId != pid || info.IsPassword || info.IsOffscreen || !info.IsEnabled ||
                !info.BoundingRectangle.Contains(cell.Bounds) || info.ControlType == ControlType.Document ||
                info.ControlType == ControlType.Window) break;
            object pattern;
            if ((depth == 0 || info.ControlType == ControlType.TabItem) &&
                node.TryGetCurrentPattern(SelectionItemPattern.Pattern, out pattern))
                return ((SelectionItemPattern)pattern).Current.IsSelected;
        }
        return null;
    }

    internal static Diagnostic EditorInfo(UI root, int pid, Rows.Cell anchor, Target target = null,
        Diagnostic report = null, Rows.Cell pointHit = null, UI enclosing = null)
    {
        report = report ?? new Diagnostic();
        report.stage = "ancestry";
        var chain = report.chain;
        var adjacentEditors = report.adjacentEditors;
        var rootId = root.GetRuntimeId();
        var node = (pointHit ?? anchor).Element;
        int candidates = 0;
        bool outside = false;
        for (int depth = 0; depth < 16 && node != null && !node.GetRuntimeId().SequenceEqual(rootId); depth++)
        {
            var info = node.Current;
            if (info.ProcessId != pid || info.IsPassword) return report.Stop("untrusted_ancestor");
            if (info.IsOffscreen) return report.Stop("ancestor_offscreen");
            if (!info.IsEnabled) return report.Stop("ancestor_disabled");
            var type = info.ControlType;
            chain.Add(EditorCapabilities(node, anchor, depth, false));
            if (EditorType(type) && info.IsKeyboardFocusable && ((bool)node.GetCurrentPropertyValue(UI.IsValuePatternAvailableProperty) ||
                (bool)node.GetCurrentPropertyValue(UI.IsTextPatternAvailableProperty)))
            {
                if (info.BoundingRectangle.Contains(anchor.Bounds)) candidates++;
                else outside = true;
            }
            if (type == ControlType.Document || type == ControlType.Window) break;
            if (depth < 3)
            {
                var walker = TreeWalker.ControlViewWalker;
                foreach (var adjacent in new[] { walker.GetPreviousSibling(node), walker.GetNextSibling(node) })
                {
                    if (adjacent == null) continue;
                    var other = adjacent.Current;
                    if (other.ProcessId == pid && !other.IsPassword && !other.IsOffscreen && other.IsEnabled &&
                        other.IsKeyboardFocusable && other.BoundingRectangle.IntersectsWith(anchor.Bounds) &&
                        EditorType(other.ControlType))
                        adjacentEditors.Add(EditorCapabilities(adjacent, anchor, depth, true));
                }
            }
            node = TreeWalker.ControlViewWalker.GetParent(node);
        }
        report.stage = "editor";
        string reason;
        try
        {
            var editor = DraftEditor(root, pid, anchor);
            if (enclosing != null && (!editor.GetRuntimeId().SequenceEqual(enclosing.GetRuntimeId()) || ChromiumText(editor) == null))
                return report.Stop("editor_identity_mismatch");
            reason = ChromiumText(editor) == null ? "value_candidate" :
                !WebId(editor.GetRuntimeId(), false) ? "unknown_chromium_identity" :
                !WebId(anchor.Runtime, true) ? "not_generated_placeholder" : "chromium_candidate";
            if (target != null && reason == "chromium_candidate")
            {
                var native = new NativeFocusInfo();
                WebFocus(target.Handle,pid,new IntPtr(editor.GetRuntimeId()[1]),null,native);
                report.renderer = new RendererInfo { nativeFocus=native, focused=editor.Current.HasKeyboardFocus };
            }
        }
        catch (InvalidOperationException)
        {
            reason = candidates > 1 ? "multiple_candidates" : adjacentEditors.Count > 0 ? "separate_editor" :
                outside ? "outside_editor_bounds" : candidates == 0 ? "no_enclosing_editor" : "unverified_editor";
        }
        if (target != null && reason == "no_enclosing_editor" && anchor.Element.Current.FrameworkId != "Chrome")
        {
            report.stage = "ia2";
            var alternate = AccessibleEditor.Probe(target.Handle, pid, anchor, pointHit, enclosing);
            report.renderer = alternate.Info;
            reason = alternate.Reason;
            if (alternate.Ready) candidates = 1;
        }
        report.duplicates = anchor.Duplicates == null ? 1 : anchor.Duplicates.Length;
        report.reason = reason;
        report.candidates = candidates;
        report.overlappingSiblings = adjacentEditors.Count;
        return report;
    }

    internal static Diagnostic InspectPoint(UI root, int pid, Rows live, Step request, Func<Rows.Cell,UI> at, Target target = null,
        System.Drawing.Point? pointer = null)
    {
        var report = new Diagnostic { stage = "locate" };
        try
        {
            Step step;
            var reason = live.LocateDiagnostic(request, out step);
            if (reason != null) return report.Stop(reason);
            report.stage = "resolve";
            var anchor = live.Resolve(step);
            var r = anchor.Bounds;
            report.rect = new[] { r.Left, r.Top, r.Width, r.Height };
            report.duplicates = anchor.Duplicates == null ? 1 : anchor.Duplicates.Length;
            if (r != anchor.Original || r.Width < 2 || r.Height < 2) return report.Stop("anchor_clipped");
            bool editor = step.op == "editorInfo";
            report.stage = "point";
            UI enclosing;
            var first = at(anchor);
            if (target != null && StaleWebHit(target.Handle,pid,anchor,first))
            {
                report.initialMismatch = first.Current.ControlType == ControlType.Document ? "document_outside" : "data_item";
                live.Resolve(step);
                first = at(anchor);
            }
            var hit = ResolvePoint(target, pid, anchor, first, editor, report, out enclosing, pointer);
            if (hit == null) return report;
            if (editor)
            {
                if (report.NativeEditor == null) EditorInfo(root, pid, anchor, target, report, hit, enclosing);
                if (!report.pointMatched) return report;
            }
            else
            {
                report.stage = "selection";
                report.selected = ItemSelected(hit.Element, pid, hit);
                report.reason = "point_matched";
            }
            string stage = report.stage;
            report.stage = "recheck";
            live.Resolve(step);
            UI again;
            var recheck = new Diagnostic();
            var current = ResolvePoint(target, pid, anchor, at(anchor), editor, recheck, out again, pointer);
            if (current == null)
            {
                report.recheckReason = recheck.reason;
                report.native = recheck.native;
                report.anchorPoint = recheck.anchorPoint;
                report.rendererComparison = recheck.rendererComparison;
                report.sameRenderer = recheck.sameRenderer;
                report.nativeMatched = recheck.nativeMatched;
                report.sameName = recheck.sameName;
                report.sameRect = recheck.sameRect;
                report.hitType = recheck.hitType;
                report.anchorRenderer = recheck.anchorRenderer;
                report.hitRenderer = recheck.hitRenderer;
                return report.Stop("point_changed");
            }
            report.recheckReason = !hit.Runtime.SequenceEqual(current.Runtime) ? "uia_identity_changed" :
                !SameEnclosing(enclosing, again) ? "enclosing_changed" : !report.SameBinding(recheck) ? "binding_changed" :
                !editor && ItemSelected(current.Element, pid, current) != report.selected ? "selection_changed" : null;
            if (report.recheckReason != null) return report.Stop("point_changed");
            report.stage = stage;
            report.row = step.row;
            report.key = step.key;
            return report;
        }
        catch (Vision.PointException ex)
        {
            report.stage = report.stage == "recheck" ? "recheck_" + ex.Stage : ex.Stage;
            return report.Stop(ex.Reason);
        }
        catch (ElementNotAvailableException) { return report.Stop("element_gone"); }
        catch (InvalidOperationException)
        {
            return report.Stop(report.stage == "point" ? "point_unavailable" : report.stage == "uia_binding" ? "uia_provider_unavailable" :
                report.stage == "resolve" || report.stage == "recheck" ? "target_changed" : "provider_unavailable");
        }
        catch (Exception) { return report.Stop("provider_unavailable"); }
    }

    static bool SameEnclosing(UI a, UI b)
    {
        return a == null ? b == null : b != null && a.GetRuntimeId().SequenceEqual(b.GetRuntimeId());
    }

    static void InspectPoints(Target target, Step[] steps, Rows previous, Reply reply)
    {
        foreach (var step in steps) ValidateDraft(step);
        target.CheckForeground();
        var baseline = previous == null ? null : previous.FrameFor(target.Token);
        var before = Vision.Geometry(target.Handle);
        var root = UI.FromHandle(target.Handle);
        Rows live;
        try
        {
            var local = steps.Length == 1 && steps[0].row != null && previous != null ?
                previous.TryBranch(root, target.Owner, target.Token, steps[0]) : null;
            live = Rows.ViewStep(steps[0]) ? Rows.CaptureView(target,true) : local ?? Rows.Capture(root, target.Owner, target.Token, true);
        }
        catch (Vision.PointException ex)
        {
            reply.results.Add(new Diagnostic { stage=ex.Stage }.Stop(ex.Reason));
            return;
        }
        catch (Exception) { throw new InvalidOperationException("UIA capture unavailable during read-only diagnostics."); }
        target.CheckForeground();
        var current = Vision.Geometry(target.Handle);
        string scan = current.Diff(before);
        Diagnostic[] results;
        if (scan != "stable")
            results = steps.Select(step => new Diagnostic { stage = "display" }.Stop("display_" + scan)).ToArray();
        else try
        {
            var pointer = Vision.Pointer();
            results = steps.Select(step => InspectPoint(root, target.Owner, live, step,
                cell => PointElement(target, cell, pointer), target, pointer)).ToArray();
            live.CheckView(target);
            current = Vision.Geometry(target.Handle);
            scan = current.Diff(before);
            if (scan != "stable")
                foreach (var result in results) { result.stage = "display"; result.Stop("display_" + scan); }
        }
        catch (Vision.PointException ex)
        {
            results = steps.Select(step => new Diagnostic { stage = ex.Stage }.Stop(ex.Reason)).ToArray();
        }
        target.CheckForeground();
        var display = new { scan, sinceRows = baseline == null ? "unknown" : current.Diff(baseline),
            current.client, current.monitor, current.dpi };
        foreach (var result in results) result.display = display;
        reply.results.AddRange(results);
    }

    static void CheckDraftDisplay(Target target, Vision.Frame baseline)
    {
        var difference = Vision.Geometry(target.Handle).Diff(baseline);
        if (difference != "stable") throw new Vision.PointException(difference, "display");
    }

    static Vision.Frame DraftDisplay(Target target, Rows previous)
    {
        var before = Vision.Geometry(target.Handle);
        var last = previous == null ? null : previous.FrameFor(target.Token);
        var diff = before.Diff(last ?? before);
        if (diff != "stable") throw new Vision.PointException(diff, "display_before_scan");
        return before;
    }

    // One-use bindings contain only identities, geometry and the digest of
    // caller-supplied text. Never keep UIA objects or a draft between batches.
    internal abstract class PrefixBinding
    {
        internal readonly Pixel Point;
        readonly byte[] digest;

        static byte[] Digest(string value)
        {
            using (var hash = System.Security.Cryptography.SHA256.Create())
                return hash.ComputeHash(Encoding.Unicode.GetBytes(value));
        }

        protected PrefixBinding(string value, Pixel point)
        {
            if (String.IsNullOrEmpty(value)) throw new InvalidOperationException("Prefix unavailable.");
            digest = Digest(value);
            Point = point;
        }

        internal bool Matches(string value) { return value != null && digest.SequenceEqual(Digest(value)); }
    }

    internal static void ValidatePrefix(Step step)
    {
        bool read = step.op == "draftPrefix";
        if (String.IsNullOrWhiteSpace(step.row) || String.IsNullOrWhiteSpace(step.key) ||
            step.id != null || step.type != null || step.control != null || step.name != null || step.waitMs != null ||
            step.minIdleSeconds != null || step.limit != null || step.offset != null ||
            (read ? step.snapshot != null || step.text != null : step.op != "continueDraft" ||
                String.IsNullOrEmpty(step.snapshot) || step.text == null || step.expect == null ||
                step.text.Length <= step.expect.Length || !step.text.StartsWith(step.expect, StringComparison.Ordinal)))
            throw new ArgumentException("Use draftPrefix with row, key and exact expect. continueDraft also needs snapshot and full text.");
        foreach (var value in read ? new[] { step.expect } : new[] { step.expect, step.text })
            ValidateDraft(new Step { op = "draft", name = "Prefix", row = step.row, key = step.key, expect = "", text = value });
    }

    // Only the first read may choose a point. Avoid asking any foreign window's
    // accessibility provider about an occluded pixel. Never move or click here.
    internal static Pixel PrefixPoint(IntPtr window, Rows.Cell cell, Pixel? bound = null, Func<Pixel,bool> accept = null)
    {
        var center = Center(cell);
        var box = cell.Bounds;
        var p = bound ?? center;
        if (cell.Type != "Text" || !box.Contains(p.X, p.Y) || p.X >= box.Right || p.Y >= box.Bottom)
            throw new Vision.PointException("anchor_changed", "prefix_point");
        Pixel? missed = null;
        for (int i = 0; ; ++i)
        {
            var reason = Vision.PointOwner(window, p) ?? Vision.Cover(window, new System.Drawing.Rectangle(p.X,p.Y,1,1));
            if (reason == null)
            {
                if (bound.HasValue || accept == null || accept(p)) return p;
                missed = p;
            }
            else if (bound.HasValue || (reason != "other_top_process" && reason != "other_top_same_process"))
                throw new Vision.PointException(reason, "prefix_point");
            if (i == 4)
            {
                // Preserve the last rejected probe's classification for the caller.
                if (missed.HasValue) return missed.Value;
                throw new Vision.PointException(reason, "prefix_point");
            }
            // Start on the first line near the left edge even for a short final line.
            p = new Pixel((int)Math.Floor(box.Left + box.Width * (i % 2 == 0 ? 0.125 : 0.875)),
                (int)Math.Floor(box.Top + box.Height * (i < 2 ? 0.25 : 0.75)));
            if (!box.Contains(p.X,p.Y)) throw new Vision.PointException("anchor_clipped", "prefix_point");
        }
    }

    internal static IntPtr PrefixFocus(IntPtr window, int pid, Rows.Cell anchor)
    {
        var receivers = (anchor.Duplicates ?? new[] { anchor }).Where(c => c.Type == "Text")
            .Select(c => AccessibleEditor.AncestorRenderer(c.Element,pid,new RendererInfo()))
            .Where(h => h != IntPtr.Zero).Distinct()
            .Select(h => WebFocus(window,pid,h,null,new NativeFocusInfo()))
            .Where(h => h != IntPtr.Zero).Distinct().Take(2).ToArray();
        if (receivers.Length != 1) throw new Vision.PointException("native_focus_unavailable", "prefix_guard");
        return receivers[0];
    }

    static object DraftPrefix(Target target, Step step, Rows previous, Reply reply, out Rows receipt)
    {
        receipt = null;
        ValidatePrefix(step);
        bool read = step.op == "draftPrefix";
        target.CheckForeground();
        var state = Sample(target, 60);
        if (state.unlocked != true || state.foreground != true || !state.idleSeconds.HasValue || InputHeld())
            throw new InvalidOperationException("Prefix verification requires an unlocked foreground window.");
        if (!read && previous == null) throw new InvalidOperationException("Use draftPrefix on this same connection first.");
        var binding = read ? null : previous.TakePrefix(target.Token, step, RequireIdle(state, InputHeld(), null));
        var display = DraftDisplay(target, previous);
        var pointer = Vision.Pointer();
        var selector = new Step { op = step.op, row = step.row, key = step.key, name = step.expect };
        var root = UI.FromHandle(target.Handle);
        bool view = Rows.ViewStep(selector);
        var local = read && !view && previous != null ? previous.TryBranch(root, target.Owner, target.Token, selector) : null;
        var live = view ? Rows.CaptureView(target,true) : local ?? Rows.Capture(root, target.Owner, target.Token, true);
        CheckDraftDisplay(target, display);
        var anchor = live.Resolve(selector);
        Action<Pixel> guardAt = at => {
            var now = Sample(target, 60);
            if (InputHeld()) throw new Vision.PointException("input_held", "prefix_guard");
            if (now.idleSeconds.HasValue && now.last != state.last) throw new Vision.PointException("input_changed", "prefix_guard");
            if (now.unlocked != true || now.foreground != true || now.minimized != false || !now.idleSeconds.HasValue)
                throw new Vision.PointException("desktop_changed", "prefix_guard");
            if (!read) RequireIdle(now, InputHeld(), state.last);
            CheckDraftDisplay(target, display);
            if (view) live.CheckView(target);
            Vision.CheckPoint(target.Handle, at, pointer, "prefix_guard");
        };
        bool web = anchor.Element.Current.FrameworkId == "Chrome" && WebId(anchor.Runtime,false);
        if ((view && !web) || (!read && web != (binding is WebPrefix)))
            throw new Vision.PointException("provider_changed","prefix_guard");
        if (web)
            return ResumeWebDraft(target,live,selector,anchor,step,previous,(WebPrefix)binding,state.last,display,
                view ? "renderer" : local == null ? "window" : "subtree",guardAt,()=>UI.FocusedElement,out receipt);
        var prior = (AccessibleEditor.NativePrefix)binding;
        var point = new Pixel();
        Action guard = () => guardAt(point);
        // Before binding, a UIA hit can be the view's pane or an unrelated
        // control. Only skip a type mismatch on the same, stable input target.
        // No retry after a native mismatch, a verified point or any write.
        var focus = PrefixFocus(target.Handle,target.Owner,anchor);
        int probes = 0;
        Diagnostic check = null;
        Func<Pixel,bool> probeAt = candidate => {
            point = candidate;
            guard();
            if (probes > 0 && PrefixFocus(target.Handle,target.Owner,anchor) != focus)
                throw new Vision.PointException("focus_changed", "prefix_guard");
            var current = live.Resolve(selector);
            PrefixPoint(target.Handle, current, point);
            var hit = PointElement(target, current, pointer, point);
            check = new Diagnostic();
            ++probes;
            var match = NativePoint(target, current, hit, true, check, pointer, step.expect, point);
            guard();
            PrefixPoint(target.Handle, current, point);
            if (match != null && !check.NativeEditor.ReceivesPrefix(focus))
                throw new Vision.PointException("focus_changed", "prefix_guard");
            return match != null;
        };
        Func<AccessibleEditor> probe = () => {
            if (read && probes == 0)
                point = PrefixPoint(target.Handle,anchor,null,p => probeAt(p) || check.reason != "uia_type_mismatch");
            else probeAt(point);
            if (check.NativeEditor == null)
            {
                // Preserve the failed response contract. A failed probe never creates a receipt.
                if (read) reply.results.Add(new { readOnly = true, verified = false, check.stage, check.reason,
                    anchorPoint = new[] { point.X, point.Y }, probes, check.hitType, check.sameName, check.sameRect,
                    check.rendererComparison, check.native, check.renderer });
                throw check.Failure();
            }
            return check.NativeEditor;
        };
        if (!read) point = PrefixPoint(target.Handle,anchor,prior.Point);
        var editor = probe();
        if (read)
        {
            var verified = editor.BindPrefix();
            if (!verified.SamePrefixEditor(probe()))
                throw new InvalidOperationException("Focused prefix changed or native focus unavailable.");
            string id;
            receipt = Rows.PrefixReceipt(target.Token, step, verified, state.last, out id, display);
            return new { verified = true, readOnly = true, caretAtEnd = true, matchedUtf16 = step.expect.Length,
                anchorPoint = new[] { point.X, point.Y }, probes, scope = local == null ? "window" : "subtree", snapshot = id };
        }
        if (!prior.SamePrefixEditor(editor)) throw new InvalidOperationException("Prefix editor changed. No input sent.");
        return editor.Write(target.Handle, target.Owner, step.text, guard, () => {
            if (!prior.SamePrefixEditor(probe()) || !previous.Matches(target.Token, step.snapshot))
                throw new InvalidOperationException("Draft target changed.");
        }, dy => live.CheckDraftPeers(selector, anchor, dy), null);
    }

    // Observations from this request only. A translated placeholder can prove
    // growth even if the following hit check fails. It cannot authorize input.
    internal sealed class DraftProgress
    {
        internal string Phase = "before_focus";
        internal bool? Expanded;
        internal bool Sent;
    }

    static object WriteDraft(Target target, Step step, Rows previous, DraftProgress progress)
    {
        target.CheckForeground();
        var state = Sample(target, 60);
        if (state.unlocked != true || state.foreground != true || !state.idleSeconds.HasValue || InputHeld())
            throw new InvalidOperationException("Draft requires an unlocked foreground window and no held input.");
        var display = DraftDisplay(target, previous);
        var root = UI.FromHandle(target.Handle);
        var local = previous == null ? null : previous.TryBranch(root, target.Owner, target.Token, step);
        var live = local ?? Rows.Capture(root, target.Owner, target.Token, true);
        CheckDraftDisplay(target, display);
        var anchor = live.Resolve(step);
        var pointer = Vision.Pointer();
        UI enclosing;
        var binding = new Diagnostic();
        var hit = ResolvePoint(target, target.Owner, anchor, PointElement(target, anchor, pointer), true, binding, out enclosing, pointer);
        if (hit == null) throw binding.Failure();
        Action recheckHit = () => {
            var current = live.Resolve(step);
            UI container;
            var second = new Diagnostic();
            var part = ResolvePoint(target, target.Owner, current, PointElement(target, current, pointer), true, second, out container, pointer);
            if (part == null) throw second.Failure();
            if (!part.Runtime.SequenceEqual(hit.Runtime) || !SameEnclosing(enclosing, container) ||
                !binding.SameBinding(second))
                throw new InvalidOperationException("Draft point changed before focus.");
        };
        UI editor = null;
        var candidate = binding.NativeEditor;
        if (candidate == null && step.op == "focusDraft" && anchor.Element.Current.FrameworkId != "Chrome")
            candidate = AccessibleEditor.Probe(target.Handle, target.Owner, anchor, hit, enclosing);
        try { if (candidate == null) editor = DraftEditor(root, target.Owner, anchor); }
        catch (InvalidOperationException)
        {
            if (anchor.Element.Current.FrameworkId == "Chrome" || anchor.Type != "Text") throw;
            candidate = AccessibleEditor.Probe(target.Handle, target.Owner, anchor, hit, enclosing);
        }
        if (candidate != null)
        {
            if (!candidate.Ready) throw new InvalidOperationException(candidate.Reason + ". No draft written.");
            return candidate.Write(target.Handle, target.Owner, step.text,
                () => {
                    RequireIdle(Sample(target, 60), InputHeld(), state.last);
                    CheckDraftDisplay(target, display);
                },
                () => {
                    recheckHit();
                    if (!candidate.SameHit(hit, target.Owner))
                        throw new InvalidOperationException("Renderer changed before focus.");
                }, dy => live.CheckDraftPeers(step, anchor, dy), (moved, stage) => {
                    stage("expand_uia_hit");
                    var current = PointElement(target, moved, pointer);
                    var after = new Diagnostic();
                    stage("expand_native_hit");
                    if (NativePoint(target, moved, current, true, after, pointer) == null) throw after.Failure();
                    CheckDraftDisplay(target, display);
                    return after.NativeEditor;
                }, progress);
        }
        var id = editor.GetRuntimeId();
        if (enclosing != null && (!id.SequenceEqual(enclosing.GetRuntimeId()) || ChromiumText(editor) == null))
            throw new InvalidOperationException("Unverified enclosing editor. No input sent.");
        Action recheck = () => {
            var current = DraftEditor(root, target.Owner, live.Resolve(step));
            if (!id.SequenceEqual(current.GetRuntimeId()))
                throw new InvalidOperationException("Draft editor changed. Read rows again.");
        };
        var bounds = editor.Current.BoundingRectangle;
        object raw;
        var value = editor.TryGetCurrentPattern(ValuePattern.Pattern, out raw) ? (ValuePattern)raw : null;
        var web = ChromiumText(editor);
        if (step.op == "focusDraft" && web == null)
            throw new InvalidOperationException("No verified Chromium editor. No focus requested.");
        if (web != null && RendererPoint(target.Handle,target.Owner,id,Center(anchor)) != "renderer_hit")
            throw new InvalidOperationException("Chromium renderer not at placeholder. Read rows again. No focus requested.");
        if (web == null && (value == null || editor.Current.ControlType == ControlType.Group))
            throw new InvalidOperationException("Editor no longer writable.");
        Action<bool> check = focused => {
            var now = Sample(target, 60);
            CheckDraftDisplay(target, display);
            if (now.unlocked != true || now.foreground != true || !now.idleSeconds.HasValue || now.last != state.last || InputHeld())
                throw new InvalidOperationException("User input or desktop changed.");
            if (web != null) RequireIdle(now, InputHeld(), state.last);
            CheckEditor(editor, target.Owner, bounds, id);
            if (value != null && value.Current.IsReadOnly) throw new InvalidOperationException("Editor is read-only.");
            if (focused && (!editor.Current.HasKeyboardFocus || !id.SequenceEqual(UI.FocusedElement.GetRuntimeId())))
                throw new InvalidOperationException("Editor does not have the keyboard focus.");
        };
        Action focus = () => {
            recheck();
            recheckHit();
            check(false);
            progress.Phase = "focus";
            Focus(target, editor);
            progress.Phase = "after_focus";
            if (web == null) recheck();
        };
        if (web != null)
            return WebDraft(target.Handle, editor, web, anchor, step.text, focus, check, (label,next) => {
                RequireIdle(Sample(target,60),InputHeld(),state.last);
                CheckDraftDisplay(target,display);
                CheckEditor(editor,target.Owner,next,id);
                CheckWebLabel(target.Handle, root, target.Owner, editor, label, ()=>PointElement(target,label,pointer));
                if (RendererPoint(target.Handle,target.Owner,id,Center(label)) != "renderer_hit")
                    throw new InvalidOperationException("Chromium renderer changed after focus. No input sent.");
                live.CheckDraftPeers(step,anchor,next.Top-bounds.Top);
                bounds = next;
            }, progress);
        var changed = new TaskCompletionSource<bool>();
        AutomationPropertyChangedEventHandler notify = (sender, args) => changed.TrySetResult(true);
        Automation.AddAutomationPropertyChangedEventHandler(editor, TreeScope.Element, notify, ValuePattern.ValueProperty);
        try
        {
            return FillDraft(step.text, focus, check, () => value.Current.Value,
                text => { progress.Sent = true; value.SetValue(text); }, () => changed.Task.Wait(1200));
        }
        finally { Automation.RemoveAutomationPropertyChangedEventHandler(editor, notify); }
    }
}
