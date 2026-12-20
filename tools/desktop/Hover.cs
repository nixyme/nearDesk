using System;
using System.Collections.Generic;
using System.Drawing;
using System.Linq;
using System.Runtime.InteropServices;
using System.Threading.Tasks;
using System.Windows.Automation;
using UI = System.Windows.Automation.AutomationElement;

internal sealed partial class Rows
{
    internal sealed class Menu
    {
        internal Step Trigger;
        internal Point Point;
        internal uint Input;
        internal readonly List<Step> Items = new List<Step>();
    }
    Menu menu;
    internal void DiscardMenu() { menu = null; }

    internal Menu TakeMenu(string target, Step step)
    {
        var receipt = menu;
        menu = null;
        if (receipt == null || !Matches(target, step.snapshot) || !receipt.Items.Any(item =>
            item.row == step.row && item.key == step.key && item.name == step.name))
            throw new InvalidOperationException("Menu item missing, expired or already used. No click sent.");
        return receipt;
    }

    static bool IsChoice(Cell cell) { return cell.Type == "MenuItem" || cell.Type == "Hyperlink"; }

    static bool SameProvider(Cell a, Cell b)
    {
        return a.Runtime.Length >= 3 && b.Runtime.Length >= 3 && a.Runtime[0] == b.Runtime[0] &&
            a.Runtime[1] == b.Runtime[1] && a.Runtime[1] != 0;
    }

    // Test the extent of the flyout, not the distance from its farthest column.
    // A group of new links must have a common, separate branch and be connected.
    static bool Flyout(Cell origin, Cell[] choices)
    {
        if (choices.Length == 0 || choices.Length > 64) return false;
        var branch = choices.Length == 1 ? Parent(choices[0].Key) : CommonBranch(choices);
        bool links = choices.Any(c => c.Type == "Hyperlink");
        if (links && (choices.Length < 2 || branch == "" || Under(origin.Key, branch))) return false;
        if (!links && choices.Any(c => Parent(c.Key) != branch)) return false;
        double unit = Math.Max(12, Math.Min(72, Math.Max(origin.Bounds.Height, choices.Min(c => c.Bounds.Height))));
        var pending = new HashSet<Cell>(choices);
        var queue = new Queue<Cell>();
        queue.Enqueue(origin);
        while (queue.Count != 0)
        {
            var item = queue.Dequeue();
            var near = item.Bounds;
            near.Inflate(unit * (item == origin ? 4 : 7), unit * 2.5);
            foreach (var c in choices)
                if (near.IntersectsWith(c.Bounds) && pending.Remove(c)) queue.Enqueue(c);
        }
        return pending.Count == 0;
    }

    internal object MenuItems(Rows before, Step trigger, Point point, uint input, Rows priorView = null)
    {
        var origin = before.Resolve(trigger);
        var prior = new HashSet<string>((priorView ?? before).lines.SelectMany(l => l.Cells).Where(IsChoice)
            .Select(c => String.Join(".", c.Runtime)));
        var added = lines.SelectMany(l => l.Cells).Where(c => IsChoice(c) && SameProvider(origin, c) &&
            !prior.Contains(String.Join(".", c.Runtime))).ToArray();
        var binding = lines.SingleOrDefault(l => l.Cells.Any(c => c.Key == trigger.key && c.Name == trigger.name &&
            c.Runtime.SequenceEqual(origin.Runtime) && c.Bounds == origin.Bounds));
        bool group = Flyout(origin, added);
        if (binding != null && binding.Token != trigger.row)
        {
            // Rebuild the original band without just the newly opened links and their Text children.
            using (var hash = System.Security.Cryptography.SHA256.Create())
                if (!group || binding.Members == null || Fingerprint(window, binding.Members.Where(c =>
                    !added.Any(a => Under(c.Key, a.Key))), hash) != trigger.row) binding = null;
        }
        foreach (var line in lines) line.Members = null;
        var receipt = new Menu { Point = point, Input = input };
        var items = new List<object>();
        if (binding != null && group)
        foreach (var line in lines)
        foreach (var c in line.Cells)
        {
            if (!added.Contains(c) || !c.Enabled || c.Name.Length > 180 || c.Bounds != c.Original) continue;
            receipt.Items.Add(new Step { row = line.Token, key = c.Key, name = c.Name });
            items.Add(new { row = line.Token, key = c.Key, name = c.Name, type = c.Type,
                rect = new[] { c.Bounds.Left, c.Bounds.Top, c.Bounds.Width, c.Bounds.Height } });
        }
        bool verified = items.Count > 0;
        if (verified) receipt.Trigger = new Step { op = "hover", row = binding.Token, key = trigger.key, name = trigger.name };
        menu = verified ? receipt : null;
        return new { sent = "hover", verified, snapshot, items,
            reason = verified ? "menu_visible" : binding == null ? "trigger_row_changed" : "no_verified_menu" };
    }
}

internal static partial class Desktop
{
    [DllImport("user32.dll")] static extern bool ScreenToClient(IntPtr window, ref Point point);

    internal static void ValidateMenu(Step step)
    {
        bool hover = step.op == "hover";
        if (String.IsNullOrWhiteSpace(step.row) || String.IsNullOrWhiteSpace(step.key) ||
            String.IsNullOrWhiteSpace(step.name) || step.name.Length > 180 || Rows.Sensitive.IsMatch(step.name) ||
            step.id != null || step.control != null || step.expect != null || step.type != null || step.text != null ||
            step.limit != null || step.offset != null || step.minIdleSeconds != null ||
            (hover ? step.snapshot != null || step.waitMs < 100 || step.waitMs > 3000 :
                step.op != "clickMenu" || String.IsNullOrWhiteSpace(step.snapshot) || step.waitMs != null))
            throw new ArgumentException("Use hover or clickMenu alone with row, key and exact name. Click requires the hover snapshot.");
    }

    internal static uint RequireIdle(WindowState state, bool held, uint? last)
    {
        if (state.unlocked != true || state.foreground != true || state.minimized != false || held ||
            !state.idleSeconds.HasValue || state.idleSeconds < 60 || (last.HasValue && state.last != last.Value))
            throw new InvalidOperationException("Operation requires an unlocked foreground window, 60s idle and no user input.");
        return state.last;
    }

    internal static Point Center(Rows.Cell cell)
    {
        if (cell.Bounds.IsEmpty || cell.Bounds.Width < 2 || cell.Bounds.Height < 2 || cell.Original != cell.Bounds)
            throw new InvalidOperationException("Menu target clipped or unavailable.");
        return new Point((int)Math.Floor(cell.Bounds.Left + cell.Bounds.Width / 2), (int)Math.Floor(cell.Center));
    }

    static Rows.Cell CheckHit(Target target, Rows.Cell cell, Point at, Point pointer, bool hoverLabel = false)
    {
        Vision.CheckPoint(target.Handle, at, pointer);
        var hit = UI.FromPoint(new System.Windows.Point(at.X, at.Y));
        var matched = MatchHit(target.Owner, cell, hit);
        if (matched == null && hoverLabel && cell.Type == "Text" && hit != null && at == Center(cell))
        {
            // A static label can have a different UIA proxy in the point view.
            // Reuse the exact OS + renderer binding from hitInfo for hover only.
            matched = ProxyPoint(target.Handle, target.Owner, cell, hit, false, new Diagnostic(), ScreenObject(at));
            Vision.CheckPoint(target.Handle, at, pointer);
        }
        if (matched == null) throw new InvalidOperationException("Pointer would hit a different control.");
        return matched;
    }

    static Rows.Cell MatchHit(int pid, Rows.Cell cell, UI hit)
    {
        for (int depth = 0; hit != null && depth < 6; depth++, hit = TreeWalker.ControlViewWalker.GetParent(hit))
        {
            var info = hit.Current;
            if (info.ProcessId != pid || info.IsPassword || !info.IsEnabled || info.IsOffscreen) break;
            var id = hit.GetRuntimeId();
            var match = (cell.Duplicates ?? new[] { cell }).FirstOrDefault(c => c.Runtime.SequenceEqual(id) &&
                c.Name == info.Name && c.Original == info.BoundingRectangle);
            if (match != null) return match;
            if (info.ControlType != ControlType.Text && info.ControlType != ControlType.Image) break;
        }
        return null;
    }

    // Deliver a single pair to this Chromium widget only. Never retry or fall back to
    // a global mouse button if delivery becomes uncertain. No user coordinates accepted.
    internal static void WebPointer(IntPtr window, Rows.Cell cell, Point point, bool click)
    {
        var id = cell.Runtime;
        int pid = cell.Element.Current.ProcessId;
        IntPtr renderer;
        if (cell.Element.Current.FrameworkId == "Chrome" && id.Length >= 3 && id[0] == 42 && id[1] != 0)
            renderer = new IntPtr(id[1]);
        else
        {
            Accessibility.IAccessible doc;
            renderer = RendererAt(window, pid, point, out doc);
            var node = doc.accHitTest(point.X, point.Y) as Accessibility.IAccessible;
            bool matched = false;
            for (int i = 0; i < 6 && node != null; ++i, node = node.accParent as Accessibility.IAccessible)
            {
                if (((int)node.get_accState(0) & 0x20018001) != 0) break;
                int role = (int)node.get_accRole(0);
                if ((role == 12 || role == 30) && Location(node) == cell.Original && node.get_accName(0) == cell.Name)
                { matched = true; break; }
            }
            if (!matched) throw new InvalidOperationException("Unsupported menu provider or changed link.");
        }
        SendWebPointer(window,pid,renderer,point,click);
    }

    static void SendWebPointer(IntPtr window, int pid, IntPtr renderer, Point point, bool click)
    {
        var widget = GetAncestor(renderer, 1);
        if (GetAncestor(renderer, 2) != window || Pid(widget) != pid || Pid(renderer) != pid ||
            !WindowClass(renderer, "Chrome_RenderWidgetHostHWND") || !WindowClass(widget, "Chrome_WidgetWin_1") ||
            !IsWindowEnabled(widget) || !IsWindowVisible(widget) || !ScreenToClient(widget, ref point) ||
            point.X < 0 || point.Y < 0 || point.X > Int16.MaxValue || point.Y > Int16.MaxValue)
            throw new InvalidOperationException("Unverified Chromium widget.");
        var location = new IntPtr((point.Y << 16) | point.X);
        IntPtr result;
        if (!click)
        {
            if (SendMessageTimeout(widget, 0x200, IntPtr.Zero, location, 0x23, 400, out result) == IntPtr.Zero)
                throw new TimeoutException("Hover unconfirmed.");
            return;
        }
        if (SendMessageTimeout(widget, 0x201, new IntPtr(1), location, 0x23, 400, out result) == IntPtr.Zero ||
            Pid(widget) != pid || GetAncestor(renderer, 2) != window ||
            SendMessageTimeout(widget, 0x202, IntPtr.Zero, location, 0x23, 400, out result) == IntPtr.Zero)
            throw new InvalidOperationException("Widget click outcome unknown. Do not replay.");
    }

    internal static object ChooseMenu(IntPtr window, Rows.Cell cell, Point at)
    {
        // A link may be backed by the Windows accessibility proxy, with no native
        // Chromium HWND. Choose the dispatch route once, before any input.
        if (cell.Type == "Hyperlink" && cell.Invokable)
        {
            try { cell.Invoke(); }
            catch (Exception) { throw new InvalidOperationException("Link invocation outcome unknown. Do not replay."); }
            return new { sent = "clickMenu", via = "UIA", count = 1, verified = false };
        }
        WebPointer(window, cell, at, true);
        return new { sent = "clickMenu", via = "Chromium", count = 1, verified = false };
    }

    static object MenuOperation(Target target, Step step, Rows previous, out Rows next)
    {
        next = null;
        ValidateMenu(step);
        bool hover = step.op == "hover";
        if (!hover && previous == null) throw new InvalidOperationException("Use clickMenu immediately after hover on the same connection.");
        var receipt = hover ? null : previous.TakeMenu(target.Token, step);
        uint last = RequireIdle(Sample(target, 60), InputHeld(), hover ? (uint?)null : receipt.Input);
        var pointer = hover ? Vision.Pointer() : receipt.Point;
        Action guard = () => {
            RequireIdle(Sample(target, 60), InputHeld(), last);
            if (!IsWindowEnabled(target.Handle)) throw new InvalidOperationException("Window disabled.");
        };
        var root = UI.FromHandle(target.Handle);
        var local = previous != null ? previous.TryBranch(root, target.Owner, target.Token, step) : null;
        var triggerPage = !hover && local != null ? previous.TryBranch(root, target.Owner, target.Token, receipt.Trigger) : null;
        if (!hover && triggerPage == null) local = null;
        var live = local ?? Rows.Capture(root, target.Owner, target.Token, true);
        if (!hover)
        {
            if (!previous.Matches(target.Token, step.snapshot)) throw new InvalidOperationException("Menu expired.");
            var trigger = (triggerPage ?? live).Resolve(receipt.Trigger);
            CheckHit(target, trigger, receipt.Point, pointer, true);
        }
        var cell = live.Resolve(step);
        var point = Center(cell);
        CheckHit(target, cell, point, pointer, hover);
        guard();
        if (!hover && cell.Type == "Hyperlink" && cell.Invokable)
        {
            // Keep the pointer over the trigger. Moving across a gap can dismiss the menu.
            if (!previous.Matches(target.Token, step.snapshot)) throw new InvalidOperationException("Menu expired.");
            (triggerPage ?? live).Resolve(receipt.Trigger);
            cell = live.Resolve(step);
            CheckHit(target, cell, point, pointer);
            guard();
            return ChooseMenu(target.Handle, cell, point);
        }
        Vision.Move(target.Handle, point, pointer);
        if (hover)
        {
            Task.Delay(step.waitMs ?? 650).Wait();
            guard();
            Vision.CheckPoint(target.Handle, point, point);
            var after = Rows.Capture(root, target.Owner, target.Token, menuView: true);
            guard();
            CheckHit(target, live.Resolve(step), point, point, true);
            var result = after.MenuItems(live, step, point, last, local == null ? null : previous);
            next = after;
            return result;
        }
        // A hover-out handler can dismiss the menu when moving from trigger to item.
        Task.Delay(100).Wait();
        (triggerPage ?? live).Resolve(receipt.Trigger);
        cell = live.Resolve(step);
        if ((cell.Type != "MenuItem" && cell.Type != "Hyperlink") || !previous.Matches(target.Token, step.snapshot))
            throw new InvalidOperationException("Menu changed or expired.");
        CheckHit(target, cell, point, point);
        guard();
        return ChooseMenu(target.Handle, cell, point);
    }
}
