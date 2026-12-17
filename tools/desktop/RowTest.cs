// build.cmd --test-rows. No input or desktop switch. The fixture and UIA client
// both run on a new, never-displayed Windows desktop in this process only.
using System;
using System.Diagnostics;
using System.Drawing;
using System.Linq;
using System.Runtime.InteropServices;
using System.Threading;
using System.Web.Script.Serialization;
using System.Windows.Forms;
using UI = System.Windows.Automation.AutomationElement;

internal static class RowTest
{
    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern IntPtr CreateDesktop(string name, IntPtr device, IntPtr mode, int flags, int access, IntPtr security);
    [DllImport("user32.dll", SetLastError = true)] static extern bool SetThreadDesktop(IntPtr desktop);
    [DllImport("user32.dll")] static extern bool ShowWindow(IntPtr window, int command);

    public class Page
    {
        public int total { get; set; }
        public int? next { get; set; }
        public Line[] rows { get; set; }
        public string snapshot { get; set; }
    }
    public class Line { public string row { get; set; } public Cell[] cells { get; set; } }
    public class Cell
    {
        public string name { get; set; }
        public string type { get; set; }
        public string key { get; set; }
        public int[] rect { get; set; }
        public bool invoke { get; set; }
    }
    static readonly JavaScriptSerializer Json = new JavaScriptSerializer();
    static readonly ManualResetEventSlim Clicked = new ManualResetEventSlim();
    static int hit = -1;
    static int failed = 1;
    static bool slow;
    static volatile bool delayProvider;

    // Optional latency fixture. Delay the first accessibility/text query per label,
    // not the client or its deadline. No waits are added to the production worker.
    sealed class ProviderLabel : Label
    {
        bool delayed;
        protected override void WndProc(ref Message m)
        {
            if (delayProvider && !delayed && (m.Msg == 0x3d || m.Msg == 0xd || m.Msg == 0xe))
            {
                delayed = true;
                Thread.Sleep(420);
            }
            base.WndProc(ref m);
        }
    }

    static void Check(bool ok, string reason)
    {
        if (!ok) throw new Exception(reason);
    }

    static void Reject(Action action)
    {
        try { action(); }
        catch (InvalidOperationException) { return; }
        throw new Exception("Expected stale or ambiguous cell rejection");
    }

    static void Run(Form window, IntPtr handle, Label anchor)
    {
        var process = Process.GetCurrentProcess();
        int pid = process.Id;
        string windowToken = handle.ToInt64() + "-" + pid + "-" + process.StartTime.ToFileTimeUtc();
        var query = new Request { app = process.ProcessName, window = windowToken,
            steps = new[] { new Step { op = "rows", text = "Record 21" }, new Step { op = "rows", limit = 1 } } };
        Rows retained = null;
        Check(Session.BudgetMs(query) == 45000, "Shared read budget");
        Check(Session.BudgetMs(new Request { steps = new[] { new Step { op = "click", id = "x" } } }) == 15000,
            "Ordinary deadline changed");
        Check(Session.BudgetMs(new Request { steps = new[] { new Step { op = "click", row = "x" },
            new Step { op = "rows" }, new Step { op = "inspect" } } }) == 90000, "Action budget cap");
        var clock = Stopwatch.StartNew();
        delayProvider = slow;
        var reply = Json.Deserialize<Reply>(Session.Execute(query, null, ref retained));
        delayProvider = false;
        Check(reply.ok, reply.error);
        var firstRead = Json.Deserialize<Page>(Json.Serialize(reply.results[0]));
        Check(firstRead.total == 1 && firstRead.snapshot == Json.Deserialize<Page>(Json.Serialize(reply.results[1])).snapshot,
            "Consecutive reads did not share the traversal");
        Console.WriteLine("First batch {0} ms", clock.ElapsedMilliseconds);
        if (slow) Check(clock.ElapsedMilliseconds > 35000, "Slow fixture did not exercise former timeout");
        var saved = retained;
        query.steps = new[] { new Step { op = "rows", snapshot = firstRead.snapshot, offset = -1 } };
        Check(Session.BudgetMs(query) == 15000, "Cached page got traversal budget");
        clock.Restart();
        reply = Json.Deserialize<Reply>(Session.Execute(query, null, ref retained));
        Check(reply.ok && saved == retained && Json.Serialize(reply.results).Contains("Record 21"), "Snapshot reuse");
        Console.WriteLine("Cached page {0} ms", clock.ElapsedMilliseconds);
        Check(!saved.Matches("another-window", firstRead.snapshot), "Cross-window snapshot reuse");
        query.steps[0].snapshot = "expired";
        Check(!Json.Deserialize<Reply>(Session.Execute(query, null, ref retained)).ok, "Unknown snapshot accepted");
        query.steps[0] = new Step { op = "click", snapshot = firstRead.snapshot, row = firstRead.rows[0].row, name = "Open" };
        Check(!Json.Deserialize<Reply>(Session.Execute(query, null, ref retained)).ok && hit < 0, "Cached action accepted");
        var root = UI.FromHandle(handle);
        Func<Rows> capture = () => Rows.Capture(root, pid, windowToken, true);
        clock.Restart();
        var snapshot = capture();
        var all = Json.Serialize(snapshot.Page(new Step { limit = 200 }));
        Check(!all.Contains("hidden-sample") && !all.Contains("sensitive-sample"), "Exposed hidden or credential data");
        var page = Json.Deserialize<Page>(all);
        int count = page.rows.Sum(l => l.cells.Length);
        Console.WriteLine("Visible cells {0}, rows {1}, capture and encode {2} ms", count, page.total, clock.ElapsedMilliseconds);
        Check(count > 80, "Fixture did not extend beyond first 80 controls");
        var first = Json.Deserialize<Page>(Json.Serialize(snapshot.Page(new Step { limit = 3 })));
        Check(first.next == 3, "Missing next page");
        var tail = Json.Deserialize<Page>(Json.Serialize(snapshot.Page(new Step { offset = -3 })));
        Check(tail.next == null && tail.rows.Last().row == page.rows.Last().row, "Negative offset");
        var request = new Request { app = process.ProcessName,
            window = windowToken,
            steps = new[] { new Step { op = "rows", offset = -3 }, new Step { op = "rows", limit = 3 },
                new Step { op = "inspect", offset = 80, limit = 4 } } };
        var wire = new JavaScriptSerializer { RecursionLimit = 12 };
        var decoded = wire.Deserialize<Reply>(Session.Execute(request, null, ref retained));
        Check(decoded.ok, decoded.error);
        Check(decoded.results.Count == 3 && wire.Serialize(decoded.results[0]).Contains("Record 21") &&
            wire.Deserialize<object[]>(wire.Serialize(decoded.results[2])).Length == 4, "Batch / inspect offset");
        var line = page.rows.Single(l => l.cells.Any(c => c.name == "Record 21"));
        Check(line.row == firstRead.rows[0].row, "Read-only and live fingerprints differ");
        var action = line.cells.Single(c => c.name == "Open");
        Check(action.invoke && action.type == "Button" && action.rect[2] > 0, "Missing invokable duplicate");
        var read = new Step { row = line.row, op = "read", name = "Record 21", type = "Text" };
        Check(Json.Serialize(snapshot.Resolve(read).Read()).Contains("Record 21"), "Row read");
        var scroll = new Step { row = line.row, op = "scroll", key = action.key, text = "down" };
        Check(snapshot.Resolve(scroll).Bounds.Top == action.rect[1], "Scroll location");
        var filter = snapshot.Page(new Step { text = "Record 21" });
        Check(Json.Deserialize<Page>(Json.Serialize(filter)).total == 1, "Filtered row");
        var firstLine = page.rows.Single(l => l.cells.Any(c => c.name == "Record 0"));
        var step = new Step { op = "click", row = firstLine.row, name = "Open" };
        Reject(() => snapshot.Resolve(step));
        step.key = firstLine.cells.First(c => c.name == "Open").key;
        snapshot.Resolve(step);
        step.row = line.row;
        Reject(() => snapshot.Resolve(step));
        step.key = null;
        // Windows' legacy Invoke provider may synthesize keyboard input, which
        // belongs only on an active desktop. Verify the resolved HWND and run
        // the fixture button's own callback in memory without sending input.
        var resolved = capture().Resolve(step);
        var buttonHandle = new IntPtr(resolved.Element.Current.NativeWindowHandle);
        window.Invoke(new Action(() => {
            var button = Control.FromHandle(buttonHandle) as Button;
            Check(button != null && button.Parent == window, "Target outside fixture");
            button.PerformClick();
        }));
        Check(Clicked.Wait(2000) && hit == 21, "Clicked wrong record");
        window.Invoke(new Action(() => anchor.Text = "Replacement"));
        Reject(() => snapshot.Resolve(step));
        Reject(() => capture().Resolve(step));
        Console.WriteLine("PASS paging, redaction, deduplication, scoped callback, stale row rejection");
        CheckWindows(window, process.ProcessName, windowToken);
        CheckPolicy();
        CheckButton();
    }

    static void CheckWindows(Form window, string app, string token)
    {
        Rows snapshot = null;
        var query = new Request { app = app, window = token, steps = new[] { new Step { op = "status" } } };
        Func<Reply> send = () => Json.Deserialize<Reply>(Session.Execute(query, null, ref snapshot));
        Func<Desktop.WindowState> state = () => {
            var reply = send();
            Check(reply.ok, reply.error);
            var result = Json.Serialize(reply.results.Single());
            Check(!result.Contains("front") && !result.Contains("last"), "Exposed input metadata");
            return Json.Deserialize<Desktop.WindowState>(result);
        };
        var initial = state();
        Console.WriteLine("Fixture foreground={0}, minimized={1}, unlocked={2}, reason={3}",
            initial.foreground, initial.minimized, initial.unlocked, initial.reason);
        Check(initial.unlocked == true && initial.minimized == false && initial.idleSeconds.HasValue &&
            initial.requiredIdleSeconds == 60 && !initial.activated, "Idle/desktop checks failed");
        query.steps = new[] { new Step { op = "controls" } };
        if (initial.foreground == false) Check(!send().ok, "OpenSky scanned a background window");
        query.steps = new[] { new Step { op = "click", name = "Open", control = "invalid", row = "row" } };
        Check(!send().ok, "Mixed row and button selectors");
        query.steps = new[] { new Step { op = "activate", minIdleSeconds = 59 } };
        Check(!send().ok, "Shortened idle policy");
        query.steps = new[] { new Step { op = "status" }, new Step { op = "activate" } };
        Check(!send().ok, "Chained activation");
        query.steps = new[] { new Step { op = "activate" } };
        query.window = token + "0";
        Check(state().reason == "window_changed", "Stale window accepted");
        query.window = null;
        Check(!send().ok, "Activation without a window");
        window.Invoke(new Action(() => window.WindowState = FormWindowState.Minimized));
        query.steps = null;
        Check(!Json.Serialize(send().results).Contains(token), "Minimized window discovered by default");
        query.includeMinimized = true;
        var found = send();
        Check(found.ok && Json.Serialize(found.results).Contains(token), "Missing minimized fixture");
        query.includeMinimized = false;
        query.window = token;
        query.steps = new[] { new Step { op = "status" } };
        Check(state().minimized == true, "Minimized status");
        query.steps = new[] { new Step { op = "controls" } };
        Check(!send().ok, "Discovery in a minimized window");
        window.Invoke(new Action(() => ShowWindow(window.Handle, 4)));
        query.steps = new[] { new Step { op = "status" } };
        Check(state().minimized == false, "Show without activation failed");
        Console.WriteLine("PASS window identity, idle status, minimized discovery, activation restrictions");
    }

    static void CheckPolicy()
    {
        Func<int?, Desktop.WindowState> input = idle => new Desktop.WindowState {
            unlocked = true, foreground = false, minimized = false, requiredIdleSeconds = 60,
            front = new IntPtr(1), idleSeconds = idle, last = 1
        }.Evaluate(true, false);
        var ready = input(60);
        Check(ready.reason == "ready" && input(59).reason == "user_active" && input(null).reason == "idle_unknown",
            "Idle boundary");
        Check(input(61).Evaluate(false, false).reason == "window_disabled" &&
            input(61).Evaluate(true, true).reason == "user_active", "Held input or modal");
        var already = input(0);
        already.foreground = true;
        already.Evaluate(true, false);
        var minimized = input(61);
        minimized.minimized = true;
        var locked = new Desktop.WindowState { unlocked = false, reason = "locked" };
        var moved = input(60);
        moved.front = new IntPtr(2);
        var changed = input(62);
        changed.last = 2;
        int restores = 0, requests = 0;
        Func<Desktop.WindowState[], bool, Desktop.WindowState> run = (samples, allow) => {
            int index = 0;
            return Desktop.Activate(() => samples[index++], () => restores++, () => { requests++; return allow; });
        };
        Check(run(new[] { already }, true).reason == "already_foreground" &&
            run(new[] { ready, locked }, true).reason == "locked" &&
            run(new[] { ready, input(0) }, true).reason == "user_active" &&
            run(new[] { ready, moved }, true).reason == "state_changed" &&
            run(new[] { ready, changed }, true).reason == "state_changed" &&
            requests == 0 && restores == 0, "Unwanted request on changed state");
        Check(run(new[] { minimized, minimized, input(1) }, true).reason == "user_active" &&
            restores == 1 && requests == 0, "New input after restore");
        Check(run(new[] { ready, ready, input(61) }, false).reason == "foreground_denied" &&
            run(new[] { ready, ready, input(61) }, true).reason == "foreground_not_confirmed" &&
            requests == 2, "Windows refusal or unconfirmed result");
        Check(run(new[] { minimized, minimized, ready, already }, true).activated && restores == 2 && requests == 3,
            "Expected one confirmed activation");
        Console.WriteLine("PASS offline activation policy, idle boundary, rechecks, no replay");
    }

    static void CheckButton()
    {
        var control = new ControlInfo { name = "Open", role = "button", id = "same", x = -101.5, y = 1.5,
            width = 55, height = 20 };
        Check(OpenSkyControls.Safe(control), "Normal button rejected");
        Func<string> key = () => OpenSkyControls.Key("window", "root", control);
        var first = key();
        Check(first.StartsWith("-74.11.") && first == key() &&
            first != OpenSkyControls.Key("other", "root", control) &&
            first != OpenSkyControls.Key("window", "other", control), "Wrong button identity");
        control.x += 0.1;
        Check(key() != first, "Subpixel change missed");
        control.x -= 0.1;
        control.id = "replacement";
        Check(key() != first, "Same-name replacement accepted");
        control.id = "same";
        control.name = "Changed";
        Check(key() != first, "Name change missed");
        foreach (var label in new[] { "1 2 3 4 5 6", "test@example.invalid", "sk-fake", "API key", "pa\u200bss", "验证码" })
        {
            control.name = label;
            Check(!OpenSkyControls.Safe(control), "Sensitive label accepted");
        }
        Console.WriteLine("PASS OpenSky references, same-name replacement, redaction");
    }

    static void Fixture(IntPtr desktop)
    {
        var form = new Form { FormBorderStyle = FormBorderStyle.None, StartPosition = FormStartPosition.Manual,
            Location = new Point(0, 0), ClientSize = new Size(850, 640), ShowInTaskbar = false, AutoScaleMode = AutoScaleMode.None };
        Label anchor = null;
        for (int i = 0; i < 22; i++)
        {
            int n = i, y = 2 + i * 26;
            for (int j = 0; j < 4; j++)
            {
                var label = new ProviderLabel { Text = (j == 0 ? "Record " : "Field " + j + " ") + i };
                label.SetBounds(10 + j * 140, y, 130, 24);
                form.Controls.Add(label);
                if (i == 21 && j == 0) anchor = label;
            }
            var button = new Button { Text = "Open" };
            button.SetBounds(580, y, 100, 24);
            button.Click += (s, e) => { hit = n; Clicked.Set(); };
            form.Controls.Add(button);
            form.Controls.Add(new Label { Text = "Open", Bounds = button.Bounds });
            if (i == 0) form.Controls.Add(new Button { Text = "Open", Bounds = new Rectangle(700, y, 100, 24) });
        }
        form.Controls.Add(new Label { Text = "hidden-sample", Visible = false });
        form.Controls.Add(new Label { Text = "API key", Bounds = new Rectangle(10, 580, 100, 24) });
        form.Controls.Add(new Label { Text = "sensitive-sample", Bounds = new Rectangle(200, 580, 200, 24) });
        form.Controls.Add(new Label { Text = "\u9a8c\u8bc1\u7801", Bounds = new Rectangle(425, 610, 100, 24) });
        form.Controls.Add(new Label { Text = "sensitive-sample", Bounds = new Rectangle(540, 610, 200, 24) });
        form.Controls.Add(new TextBox { AccessibleName = "sensitive-sample", Text = "sensitive-sample",
            UseSystemPasswordChar = true, Bounds = new Rectangle(10, 610, 100, 24) });
        form.Shown += (s, e) => {
            var handle = form.Handle;
            new Thread(() => {
                try
                {
                    Check(SetThreadDesktop(desktop), "Cannot isolate UIA thread");
                    Run(form, handle, anchor);
                    failed = 0;
                }
                catch (Exception ex) { Console.Error.WriteLine(ex); }
                finally { form.BeginInvoke(new Action(form.Close)); }
            }).Start();
        };
        Application.Run(form);
    }

    public static int Main(string[] args)
    {
        slow = args.Length == 1 && args[0] == "--slow";
        var desktop = CreateDesktop("NearDesk-RowTest-" + Guid.NewGuid().ToString("N"),
            IntPtr.Zero, IntPtr.Zero, 0, 0x00df, IntPtr.Zero);
        if (desktop == IntPtr.Zero || !SetThreadDesktop(desktop))
        {
            Console.Error.WriteLine("Cannot isolate fixture: " + Marshal.GetLastWin32Error());
            return 2;
        }
        try
        {
            using (var timeout = new System.Threading.Timer(_ => Environment.Exit(2), null, slow ? 55000 : 20000, -1))
                Fixture(desktop);
        }
        catch (Exception e) { Console.Error.WriteLine(e.GetType().Name + " " + e.Message); }
        return failed;
    }
}
