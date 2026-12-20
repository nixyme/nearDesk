using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text;
using System.Threading.Tasks;
using System.Windows.Automation;
using Microsoft.Win32.SafeHandles;
using UI = System.Windows.Automation.AutomationElement;

internal sealed partial class Rows
{
    Desktop.Picker pendingFile;
    internal void DiscardFile() { pendingFile = null; }

    internal static Rows FileReceipt(string owner, Desktop.Picker picker, out string id)
    {
        var receipt = new Rows(owner) { pendingFile = picker };
        receipt.age.Start();
        id = receipt.snapshot;
        return receipt;
    }

    internal Desktop.Picker TakeFile(string owner, string dialog, Step step)
    {
        var picker = pendingFile;
        pendingFile = null;
        if (picker == null || !Matches(owner, step.snapshot) || picker.Window.Token != dialog || picker.Path != step.expect)
            throw new InvalidOperationException("File confirmation missing, mismatched, expired or spent. No click sent.");
        return picker;
    }
}

internal static partial class Desktop
{
    [DllImport("user32.dll")] static extern IntPtr GetWindow(IntPtr h, uint which);
    [DllImport("user32.dll")] static extern IntPtr GetDlgItem(IntPtr h, int id);
    [DllImport("user32.dll")] static extern int GetDlgCtrlID(IntPtr h);
    [DllImport("user32.dll", EntryPoint="GetWindowLongW", SetLastError=true)] static extern int WindowStyle(IntPtr h, int index);
    [DllImport("user32.dll", EntryPoint="SendMessageTimeoutW", CharSet=CharSet.Unicode)]
    static extern IntPtr ReadWindowText(IntPtr h, uint msg, IntPtr size, StringBuilder text, uint flags, uint ms, out IntPtr count);

    internal sealed class Picker
    {
        internal Target Window;
        internal IntPtr Edit, Button, NativeOwner;
        internal string Path;
        internal string Digest;
        internal long Length, Modified;
        internal uint? Input;
    }

    static string NativeText(IntPtr h)
    {
        var text = new StringBuilder(512);
        IntPtr count;
        if (ReadWindowText(h, 13, new IntPtr(text.Capacity), text, 0x23, 500, out count) == IntPtr.Zero ||
            count.ToInt64() != text.Length || text.Length >= text.Capacity - 1)
            throw new InvalidOperationException("Cannot verify native control text.");
        return text.ToString();
    }

    [StructLayout(LayoutKind.Sequential)] struct ProcessBasicInfo
    {
        internal IntPtr exit, peb, affinity, priority, pid, parent;
    }
    [DllImport("ntdll.dll")] static extern int NtQueryInformationProcess(SafeProcessHandle process, int type,
        out ProcessBasicInfo info, int size, out int actual);

    // A parent ID is only evidence when both process lifetimes still match. It
    // never authorizes a dialog by itself, even for two copies of the same EXE.
    static bool? ParentOf(Target parent, Target child)
    {
        if (parent.Owner == child.Owner || parent.Started > child.Started) return false;
        using (var process = OpenProcess(0x1000, false, child.Owner))
        {
            ProcessBasicInfo info;
            int size = Marshal.SizeOf(typeof(ProcessBasicInfo)), actual;
            if (process.IsInvalid || NtQueryInformationProcess(process, 0, out info, size, out actual) != 0 ||
                actual != size || info.pid.ToInt64() != child.Owner) return null;
            return info.parent.ToInt64() == parent.Owner;
        }
    }

    internal sealed class Association
    {
        public bool readOnly = true, distinct, ownerProcess, dialogProcess, sameSession, sameProcess, sameStart,
            sameImage, directOwner, ownerChain, hasOwner, ownerEnabled, standardClass, visible, minimized,
            enabled, foreground, standardOpen, writableEdit, editFocused, eligible;
        public bool? dialogChildOfMain, mainChildOfDialog;
        public bool uniquePair, dialogNewer, childBinding, hiddenProxy;
        public string reason;
        internal IntPtr native;
        internal bool Matches { get { return distinct && ownerProcess && dialogProcess && sameSession && sameImage &&
            (ownerChain || childBinding) && standardClass && visible && !minimized && enabled; } }
    }

    static Association Relation(Target owner, Target candidate)
    {
        var h = candidate.Handle;
        var a = new Association { distinct = h != IntPtr.Zero && h != owner.Handle,
            ownerProcess = Pid(owner.Handle) == owner.Owner, dialogProcess = Pid(h) == candidate.Owner,
            sameProcess = owner.Owner == candidate.Owner, sameStart = owner.Started == candidate.Started,
            ownerEnabled = IsWindowEnabled(owner.Handle), standardClass = WindowClass(h, "#32770"),
            visible = IsWindowVisible(h), minimized = IsIconic(h), enabled = IsWindowEnabled(h),
            foreground = GetForegroundWindow() == h, native = GetWindow(h, 4) };
        var first = new StringBuilder(2048);
        var second = new StringBuilder(2048);
        a.sameSession = OwnerStart(owner.Owner, null, first) == owner.Started && owner.Started > 0 &&
            OwnerStart(candidate.Owner, null, second) == candidate.Started && candidate.Started > 0;
        a.sameImage = a.sameSession && first.ToString().Equals(second.ToString(), StringComparison.OrdinalIgnoreCase);
        a.dialogNewer = candidate.Started > owner.Started;
        a.dialogChildOfMain = ParentOf(owner, candidate);
        a.mainChildOfDialog = ParentOf(candidate, owner);
        a.hasOwner = a.native != IntPtr.Zero;
        a.directOwner = a.native == owner.Handle;
        var link = a.native;
        for (int depth = 0; depth < 8 && link != IntPtr.Zero; depth++)
        {
            if (link == owner.Handle) { a.ownerChain = true; break; }
            int pid = Pid(link);
            if (pid != owner.Owner && pid != candidate.Owner) break;
            link = GetWindow(link, 4);
        }
        // A dedicated picker subprocess can use a null owner. Never infer this
        // relation from a title, executable basename or foreground position.
        var parent = GetWindow(owner.Handle, 4);
        a.hiddenProxy = a.hasOwner && Pid(a.native) == candidate.Owner && !IsWindowVisible(a.native) &&
            GetWindow(a.native, 4) == IntPtr.Zero;
        if (a.sameImage && a.dialogNewer && a.dialogChildOfMain == true && (!a.hasOwner || a.hiddenProxy) &&
            (parent == IntPtr.Zero || (Pid(parent) == owner.Owner && !IsWindowVisible(parent))) && !WindowClass(owner.Handle, "#32770"))
        {
            bool ambiguous = false;
            bool scanned = EnumWindows((w, unused) => {
                if (w == owner.Handle || w == h || !IsWindowVisible(w)) return true;
                int pid = Pid(w);
                if (pid == owner.Owner || pid == candidate.Owner)
                {
                    // Ignore non-activating overlays, never another document or dialog.
                    if (!WindowClass(w, "#32770") && (WindowStyle(w, -20) & 0x08000000) != 0) return true;
                    ambiguous = true;
                }
                else if (WindowClass(w, "#32770"))
                {
                    var path = new StringBuilder(2048);
                    if (OwnerStart(pid, null, path) > 0 && String.Equals(first.ToString(), path.ToString(), StringComparison.OrdinalIgnoreCase))
                        ambiguous = true;
                }
                return !ambiguous;
            }, IntPtr.Zero);
            a.uniquePair = scanned && !ambiguous;
            a.childBinding = a.uniquePair;
        }
        return a;
    }

    internal static Association PickerInfo(Target owner, Target candidate)
    {
        var a = Relation(owner, candidate);
        a.reason = !a.distinct ? "same_window" : !a.sameSession || !a.ownerProcess || !a.dialogProcess ? "identity_changed" :
            !a.sameImage ? "different_image" : !a.standardClass ? "not_standard_dialog" : !a.foreground ? "not_foreground" :
            !a.visible || a.minimized || !a.enabled ? "unavailable" : !a.Matches ? "no_verified_binding" : "ready";
        if (a.sameImage && a.standardClass && a.distinct && a.visible && a.dialogProcess)
        {
            try
            {
                var picker = PickerControls(candidate, a.native);
                a.standardOpen = true;
                FileValue(picker);
                a.writableEdit = true;
                a.editFocused = UI.FromHandle(picker.Edit).Current.HasKeyboardFocus;
            }
            catch (Exception) { if (a.reason == "ready") a.reason = a.standardOpen ? "edit_unavailable" : "not_standard_open"; }
        }
        a.eligible = a.Matches && a.foreground && a.standardOpen && a.writableEdit;
        return a;
    }

    internal static Picker IdentifyPicker(Target owner, Target candidate)
    {
        var a = Relation(owner, candidate);
        if (!a.Matches) throw new InvalidOperationException("Unverified Open dialog. Use fileDialogInfo for read-only diagnostics.");
        return PickerControls(candidate, a.native);
    }

    // Windows uses 1148 for the outer pane, ComboBox and Edit. IDOK can appear as
    // a UIA Pane, too. Verify native control classes/ancestry before using either.
    static Picker PickerControls(Target candidate, IntPtr native)
    {
        var dialog = candidate.Handle;
        var title = new StringBuilder(64);
        if (GetWindowText(dialog, title, title.Capacity) == 0 || (title.ToString() != "打开" && title.ToString() != "Open"))
            throw new InvalidOperationException("Only the standard Open dialog is supported.");
        var button = GetDlgItem(dialog, 1);
        var cancel = GetDlgItem(dialog, 2);
        if (button == IntPtr.Zero || !WindowClass(button, "Button") || !IsWindowVisible(button) || Pid(button) != candidate.Owner ||
            !WindowClass(cancel, "Button") || Pid(cancel) != candidate.Owner || !IsWindowVisible(cancel) || GetAncestor(button, 1) != dialog)
            throw new InvalidOperationException("Missing standard Open and Cancel buttons.");
        var label = NativeText(button).Replace("&", "");
        if (label != "打开(O)" && label != "打开" && label != "Open")
            throw new InvalidOperationException("Open button label changed.");
        var edits = new List<IntPtr>();
        EnumChildWindows(dialog, (child, unused) => {
            if (GetDlgCtrlID(child) == 1148 && IsWindowVisible(child) && WindowClass(child, "Edit")) edits.Add(child);
            return true;
        }, IntPtr.Zero);
        if (edits.Count != 1) throw new InvalidOperationException("Expected one visible filename Edit (1148).");
        var edit = edits[0];
        var combo = GetAncestor(edit, 1);
        var pane = GetAncestor(combo, 1);
        if (Pid(edit) != candidate.Owner || !IsWindowEnabled(edit) || GetAncestor(edit, 2) != dialog ||
            !WindowClass(combo, "ComboBox") || GetDlgCtrlID(combo) != 1148 || !WindowClass(pane, "ComboBoxEx32") ||
            GetDlgItem(dialog, 1148) != pane)
            throw new InvalidOperationException("Filename editor hierarchy changed.");
        return new Picker { Window = candidate, Edit = edit, Button = button, NativeOwner = native };
    }

    internal static readonly HashSet<string> DataExtensions = new HashSet<string>(StringComparer.OrdinalIgnoreCase) {
        ".zip", ".rar", ".7z", ".pdf", ".csv", ".txt", ".png", ".jpg", ".jpeg", ".webp", ".docx", ".xlsx", ".pptx" };

    static void CheckLocalPath(string path)
    {
        if (new DriveInfo(path.Substring(0, 3)).DriveType != DriveType.Fixed || Path.GetFullPath(path) != path)
            throw new IOException();
        // Check from the root down, before resolving a child through a junction.
        string current = path.Substring(0, 3);
        foreach (var component in path.Substring(3).Split('\\'))
        {
            current = Path.Combine(current, component);
            if ((File.GetAttributes(current) & (FileAttributes.ReparsePoint | FileAttributes.Offline)) != 0) throw new IOException();
        }
    }

    internal static void VerifyFile(string path, Picker picker, bool first)
    {
        if (String.IsNullOrEmpty(path) || path.Length < 8 || path.Length > 259 || path[1] != ':' || path[2] != '\\' ||
            !((path[0] >= 'A' && path[0] <= 'Z') || (path[0] >= 'a' && path[0] <= 'z')) ||
            path.Any(Char.IsControl) ||
            path.Substring(3).Split('\\').Any(s => s.Length == 0 || s.EndsWith(".") || s.EndsWith(" ") ||
                s.IndexOfAny(Path.GetInvalidFileNameChars()) >= 0) || !DataExtensions.Contains(Path.GetExtension(path)))
            throw new ArgumentException("Specify one absolute path to a supported local data file.");
        try
        {
            CheckLocalPath(path);
            var file = new FileInfo(path);
            if (!file.Exists) throw new IOException();
            if (first)
            {
                picker.Path = path;
                picker.Length = file.Length;
                picker.Modified = file.LastWriteTimeUtc.Ticks;
            }
            else if (picker.Path != path || picker.Length != file.Length || picker.Modified != file.LastWriteTimeUtc.Ticks)
                throw new IOException();
        }
        catch (Exception) { throw new InvalidOperationException("Local data file missing, inaccessible, linked or changed."); }
    }

    static ValuePattern FileValue(Picker picker)
    {
        var edit = UI.FromHandle(picker.Edit);
        var info = edit.Current;
        object pattern;
        if (info.ControlType != ControlType.Edit || info.ProcessId != picker.Window.Owner || info.NativeWindowHandle != picker.Edit.ToInt32() ||
            info.AutomationId != "1148" || !info.IsEnabled || info.IsOffscreen || info.IsPassword ||
            !Object.Equals(edit.GetCurrentPropertyValue(UI.IsPasswordProperty, true), false) ||
            !edit.TryGetCurrentPattern(ValuePattern.Pattern, out pattern) || ((ValuePattern)pattern).Current.IsReadOnly)
            throw new InvalidOperationException("Filename Edit unavailable, read-only or protected.");
        return (ValuePattern)pattern;
    }

    internal static bool ValidDigest(string digest)
    {
        return digest != null && digest.Length == 64 && digest.All(Uri.IsHexDigit);
    }

    internal static bool FileMatches(Picker file, string digest)
    {
        VerifyFile(file.Path, file, false);
        try
        {
            using (var data = new FileStream(file.Path, FileMode.Open, FileAccess.Read, FileShare.Read, 65536, FileOptions.SequentialScan))
            using (var sha = SHA256.Create())
            {
                string hash = BitConverter.ToString(sha.ComputeHash(data)).Replace("-", "");
                VerifyFile(file.Path, file, false);
                return data.Length == file.Length && hash.Equals(digest, StringComparison.OrdinalIgnoreCase);
            }
        }
        catch (Exception) { throw new InvalidOperationException("File unavailable, busy or changed during verification."); }
    }

    internal static object VerifyTransfer(Step step)
    {
        if (!ValidDigest(step.expect) || step.snapshot != null || step.id != null || step.name != null || step.limit != null ||
            step.type != null || step.key != null || step.row != null || step.waitMs != null || step.control != null ||
            step.minIdleSeconds != null || step.offset != null) throw new ArgumentException("Specify a data file and its expected SHA-256.");
        var file = new Picker();
        VerifyFile(step.text, file, true);
        bool verified = FileMatches(file, step.expect);
        return new { stage = "remote_disk", verified, applicationVerified = false, readOnly = true };
    }

    static Notice WatchNotices(Target target, string text, RegionAnchor[] region)
    {
        var root = UI.FromHandle(target.Handle);
        if (region == null) return new Notice(root, target.Owner, text, target.CheckForeground);
        uint? last = null;
        var live = Rows.Capture(root, target.Owner, target.Token, true, imageView: true);
        var area = live.RegionBounds(region, target.Owner);
        Action guard = () => {
            last = RequireIdle(Sample(target, 60), InputHeld(), last);
            if (live.RegionBounds(region, target.Owner) != area) throw new InvalidOperationException("Boundaries moved.");
            var pointer = Vision.Pointer();
            foreach (var anchor in region)
            {
                var cell = live.Anchor(anchor);
                CheckHit(target, cell, Center(cell), pointer);
            }
        };
        return new Notice(root, target.Owner, text, target.CheckForeground, () =>
            Vision.ReadRegion(target, area, "", guard).Items.Select(item => item.name).ToArray(), live);
    }

    // Baseline names before IDOK. Re-exposing a static title, or re-creating it with
    // a new runtime ID when the picker closes, is not a new application notice.
    internal sealed class Notice : IDisposable
    {
        readonly UI root;
        readonly int pid;
        readonly string[] filters;
        readonly Action check;
        readonly Func<string[]> frame;
        internal int Frames { get; private set; }
        readonly HashSet<string> seen = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        readonly Stopwatch timer = new Stopwatch();
        readonly List<Entry> entries = new List<Entry>();
        internal sealed class Entry { public string text, via; public long ms; }
        readonly AutomationPropertyChangedEventHandler property;
        readonly StructureChangedEventHandler structure;
        volatile bool active;

        internal Notice(UI root, int pid, string filter, Action check, Func<string[]> frame = null, Rows baseline = null)
        {
            filters = (filter ?? "").Split('|').Select(s => s.Trim()).ToArray();
            if (filters.Length > 8 || filters.Any(s => s.Length < 2 || s.Length > 64 || s.Any(Char.IsControl) || Rows.Sensitive.IsMatch(s)))
                throw new ArgumentException("Specify 1-8 short non-sensitive notice phrases separated by |.");
            this.root = root; this.pid = pid; this.check = check; this.frame = frame;
            if (baseline != null) baseline.ExcludeLabels(seen, Accept);
            else
            {
                var cache = new CacheRequest { AutomationElementMode = AutomationElementMode.None };
                cache.Add(UI.NameProperty);
                var safe = new AndCondition(new PropertyCondition(UI.ProcessIdProperty, pid),
                    new PropertyCondition(UI.IsPasswordProperty, false), new NotCondition(new PropertyCondition(UI.ControlTypeProperty, ControlType.Edit)));
                using (cache.Activate())
                    foreach (UI node in root.FindAll(TreeScope.Descendants, safe))
                        if (Accept(node.Cached.Name)) seen.Add(Vision.Normalize(node.Cached.Name));
            }
            property = (obj, args) => Observe(obj as UI, false);
            structure = (obj, args) => Observe(obj as UI, true);
            Automation.AddAutomationPropertyChangedEventHandler(root, TreeScope.Subtree, property, UI.NameProperty, UI.IsOffscreenProperty);
            try { Automation.AddStructureChangedEventHandler(root, TreeScope.Subtree, structure); }
            catch { Automation.RemoveAutomationPropertyChangedEventHandler(root, property); throw; }
        }

        bool Accept(string label)
        {
            return !String.IsNullOrWhiteSpace(label) && label.Length <= 96 &&
                filters.Any(s => Vision.Normalize(label).IndexOf(Vision.Normalize(s), StringComparison.OrdinalIgnoreCase) >= 0) &&
                Vision.SafeLabel(label);
        }

        internal void Add(string label, string via, long ms)
        {
            if (!Accept(label)) return;
            lock (entries)
                if (active && entries.Count < 16 && seen.Add(Vision.Normalize(label)))
                    entries.Add(new Entry { text = label, via = via, ms = ms });
        }

        void Observe(UI node, bool children)
        {
            if (!active || node == null) return;
            long ms = timer.ElapsedMilliseconds;
            try
            {
                var info = node.Current;
                if (info.ProcessId != pid || info.IsPassword || info.IsOffscreen || info.ControlType == ControlType.Edit) return;
                if (info.ControlType != ControlType.Text && info.ControlType != ControlType.StatusBar && info.ControlType != ControlType.ToolTip)
                {
                    if (children)
                    {
                        var walker = TreeWalker.ControlViewWalker;
                        var child = walker.GetLastChild(node);
                        for (int i = 0; child != null && i < 4 && active; i++, child = walker.GetPreviousSibling(child)) Observe(child, false);
                    }
                    return;
                }
                string label = info.Name;
                if (!Accept(label) || info.BoundingRectangle.IsEmpty) return;
                lock (entries) if (entries.Count == 16 || seen.Contains(Vision.Normalize(label))) return;
                var rootId = root.GetRuntimeId();
                for (int depth = 0; node != null && depth < 32; depth++, node = TreeWalker.ControlViewWalker.GetParent(node))
                {
                    var current = node.Current;
                    if (current.ProcessId != pid || current.IsPassword || current.IsOffscreen || current.ControlType == ControlType.Edit) return;
                    if (!rootId.SequenceEqual(node.GetRuntimeId())) continue;
                    check();
                    Add(label, "UIA", ms);
                    break;
                }
            }
            catch (Exception) { /* A disappearing or untrusted event is not evidence. */ }
        }

        internal void Start() { timer.Start(); active = true; }
        internal Entry[] Wait(int ms)
        {
            // Optional bounded exposures, never a desktop recording or a retry of the click.
            if (frame != null)
            foreach (int at in new[] { 160, 680, 1600 })
            {
                if (at >= ms || timer.ElapsedMilliseconds >= ms) break;
                int delay = at - (int)timer.ElapsedMilliseconds;
                if (delay > 0) Task.Delay(delay).Wait();
                long time = timer.ElapsedMilliseconds;
                try
                {
                    var labels = frame();
                    Frames++;
                    foreach (var label in labels) Add(label, "OCR", time);
                }
                catch (Exception) { break; } // Anchor lost, foreground changed or OCR unavailable.
            }
            int remaining = ms - (int)timer.ElapsedMilliseconds;
            if (remaining > 0) Task.Delay(remaining).Wait();
            lock (entries)
            {
                active = false;
                return entries.OrderBy(e => e.ms).ToArray();
            }
        }
        public void Dispose()
        {
            active = false;
            try { Automation.RemoveStructureChangedEventHandler(root, structure); }
            finally { Automation.RemoveAutomationPropertyChangedEventHandler(root, property); }
        }
    }

    internal static void CheckPicker(Target owner, Picker picker)
    {
        var now = IdentifyPicker(owner, picker.Window);
        if (now.NativeOwner != picker.NativeOwner || now.Edit != picker.Edit || now.Button != picker.Button)
            throw new InvalidOperationException("Picker owner or controls changed.");
    }

    internal static object PickerAction(Picker picker, Step step, Action guard, out Rows next, string owner, Notice watch = null)
    {
        next = null;
        bool fill = step.op == "fileName", confirm = step.op == "confirmFile";
        string path = fill ? step.text : step.expect;
        guard();
        var value = FileValue(picker);
        if (path == null)
        {
            bool empty = value.Current.Value == "" && NativeText(picker.Edit) == "";
            guard();
            return new { dialog = picker.Window.Token, type = "Edit", id = "1148", empty, readOnly = true };
        }
        VerifyFile(path, picker, !confirm);
        if (picker.Digest != null && !FileMatches(picker, picker.Digest))
            throw new InvalidOperationException("File digest changed or mismatched. No input sent.");
        guard();
        if (fill)
        {
            if (value.Current.Value != "" || NativeText(picker.Edit) != "")
                throw new InvalidOperationException("Filename is not empty. No replacement.");
            guard();
            if (NativeText(picker.Edit) != "") throw new InvalidOperationException("Filename changed before write.");
            try { value.SetValue(path); }
            catch (Exception) { throw new InvalidOperationException("Filename write uncertain. Check the dialog. Do not replay."); }
        }
        guard();
        string actual = FileValue(picker).Current.Value;
        if (actual != path || NativeText(picker.Edit) != path)
            throw new InvalidOperationException("Exact filename readback failed. No click sent.");
        VerifyFile(path, picker, false);
        guard();
        if (!confirm)
        {
            string snapshot;
            next = Rows.FileReceipt(owner, picker, out snapshot);
            return new { dialog = picker.Window.Token, verified = true, value = actual, snapshot, opened = false, readOnly = !fill,
                nativeMatched = true, digestVerified = picker.Digest != null };
        }
        if (!IsWindowEnabled(picker.Button) || NativeText(picker.Edit) != path)
            throw new InvalidOperationException("Open disabled or filename changed. No click sent.");
        // BM_CLICK targets IDOK only. A timeout is indeterminate, never a request to click again.
        IntPtr result;
        if (watch != null) watch.Start();
        if (SendMessageTimeout(picker.Button, 0xf5, IntPtr.Zero, IntPtr.Zero, 0x23, 1800, out result) == IntPtr.Zero)
            throw new InvalidOperationException("Open outcome unknown. Check the application. Do not replay.");
        var notices = watch == null ? new Notice.Entry[0] : watch.Wait(step.waitMs ?? 2500);
        return new { sent = "confirmFile", count = 1, dialogClosed = !IsWindowVisible(picker.Window.Handle),
            notice = notices.Select(n => n.text).FirstOrDefault(), notices, frames = watch == null ? 0 : watch.Frames,
            digestVerified = picker.Digest != null, verified = false };
    }

    static object FileOperation(Target owner, Target candidate, string dialog, Step step, Rows previous, out Rows next, string digest, RegionAnchor[] region)
    {
        next = null;
        bool fill = step.op == "fileName", confirm = step.op == "confirmFile";
        if (step.id != null || step.name != null || step.key != null || step.row != null || step.type != null || step.control != null ||
            step.limit != null || step.offset != null || step.minIdleSeconds != null ||
            (step.waitMs != null && (!confirm || step.text == null || step.waitMs < 100 || step.waitMs > 8000)) ||
            (fill ? step.expect != "" || String.IsNullOrEmpty(step.text) : !confirm && step.text != null) ||
            (digest != null && (!ValidDigest(digest) || (!fill && !(step.op == "fileDialog" && step.expect != null)))) ||
            (confirm ? String.IsNullOrEmpty(step.snapshot) || previous == null : step.snapshot != null) ||
            (step.op == "fileDialogInfo" && step.expect != null) ||
            ((fill || confirm || step.expect != null) && String.IsNullOrEmpty(dialog)) || (confirm && String.IsNullOrEmpty(step.expect)))
            throw new ArgumentException("Use fileDialog alone, then fileName with dialog and empty expect. Confirm separately with snapshot and exact path.");
        var receipt = confirm ? previous.TakeFile(owner.Token, dialog, step) : null;
        owner.Check();
        if (candidate == null) throw new InvalidOperationException("No matching application dialog. Select the exact dialog token.");
        if (step.op == "fileDialogInfo") return PickerInfo(owner, candidate);
        candidate.CheckForeground();
        if (dialog == null && (candidate.Owner != owner.Owner || GetWindow(candidate.Handle, 4) == IntPtr.Zero))
            throw new InvalidOperationException("Specify the exact dialog token for a separate picker process.");
        var picker = receipt ?? IdentifyPicker(owner, candidate);
        if (!confirm) picker.Digest = digest;
        if (dialog != null && picker.Window.Token != dialog) throw new InvalidOperationException("Open dialog changed.");
        Action guard = () => {
            owner.Check();
            CheckPicker(owner, picker);
            if (step.op == "fileDialog" && step.expect == null) picker.Window.CheckForeground();
            else picker.Input = RequireIdle(Sample(picker.Window, 60), InputHeld(), picker.Input);
            if (confirm && !previous.Matches(owner.Token, step.snapshot)) throw new InvalidOperationException("File confirmation expired.");
        };
        using (var watch = confirm && step.text != null ? WatchNotices(owner, step.text, region) : null)
            return PickerAction(picker, step, guard, out next, owner.Token, watch);
    }
}
