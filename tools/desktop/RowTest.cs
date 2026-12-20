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
    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern IntPtr CreateWindowEx(uint exStyle, string cls, string title, uint style, int x, int y, int width, int height,
        IntPtr owner, IntPtr menu, IntPtr instance, IntPtr param);
    [DllImport("user32.dll", SetLastError = true)] static extern bool SetLayeredWindowAttributes(IntPtr window, uint colorKey, byte alpha, uint flags);
    [DllImport("user32.dll")] static extern bool DestroyWindow(IntPtr window);

    public class Page
    {
        public int total { get; set; }
        public int? next { get; set; }
        public Line[] rows { get; set; }
        public string snapshot { get; set; }
    }
    public class Delta : Page
    {
        public bool changed { get; set; }
        public bool verified { get; set; }
        public bool notified { get; set; }
        public int scans { get; set; }
        public string[] removed { get; set; }
        public int removedTotal { get; set; }
        public bool truncated { get; set; }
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
    static bool benchmark;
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
        Check(Session.BudgetMs(new Request { steps=new[]{new Step{op="focus",name="Details"}} })==45000,"Focus deadline");
        var refresh = new Step { op = "refreshRows", row = "row", key = "key" };
        Check(Session.BudgetMs(new Request { steps = new[] { refresh } }) == 90000, "Bounded live refresh budget");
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
        var guard = new Request { app=query.app, window=windowToken,
            steps = new[] { new Step { op="click", name="Open" }, refresh } };
        reply = Json.Deserialize<Reply>(Session.Execute(guard, null, ref retained));
        Check(!reply.ok && reply.error.Contains("refreshRows") && reply.results.Count == 0 && hit < 0,
            "Mixed refresh batch not rejected before execution");
        guard.steps = new[] { refresh };
        reply = Json.Deserialize<Reply>(Session.Execute(guard, null, ref retained));
        Check(!reply.ok && reply.error.Contains("foreground") && reply.results.Count == 0, "Background refresh allowed");
        var view = new Step { op="viewRows", limit=2 };
        var link = new Step { op="click",row="v.invalid",name="Open",key="1" };
        var batch = new Request { app=query.app,window=windowToken,steps=new[]{view} };
        Check(Session.BudgetMs(batch)==45000,"Missing viewRows deadline");
        view.waitMs=3000;
        Check(Session.BudgetMs(batch)==48000,"Missing renderer wait budget");
        view.waitMs=Int32.MaxValue;
        Check(Session.BudgetMs(batch)==55000,"Unbounded renderer wait");
        foreach (var bad in new[] {view, new Step{op="viewRows",waitMs=-1},new Step{op="viewRows",expect="API key"}})
        {
            batch.steps=new[]{bad};
            var refused=Json.Deserialize<Reply>(Session.Execute(batch,null,ref retained));
            Check(!refused.ok && refused.error.Contains("Use viewRows alone") && refused.results.Count==0,"Unsafe view filter accepted");
        }
        view.waitMs=3000;
        var observation = new Step {op="observeRows",expect="Overview",text="Item",waitMs=2300};
        batch.steps=new[]{observation};
        Check(Session.BudgetMs(batch)==47300,"Missing observation deadline");
        foreach (var invalid in new[] { new[]{new Step{op="observeRows",text="Item"}},
            new[]{new Step{op="observeRows",expect="Overview"}},
            new[]{new Step{op="observeRows",expect="Overview",text="Item",snapshot="old"}},
            new[]{new Step{op="observeRows",expect="Overview",text="Item",key="1"}},
            new[]{new Step{op="observeRows",expect="Overview",text="API key"}},
            new[]{new Step{op="observeRows",expect="Overview",text="Item",waitMs=10001}},
            new[]{new Step{op="click",name="Open"},observation},new[]{observation,new Step{op="click",name="Open"}} })
        {
            batch.steps=invalid;
            var refusal=Json.Deserialize<Reply>(Session.Execute(batch,null,ref retained));
            Check(!refusal.ok && refusal.results.Count==0 && hit<0,"Invalid or mixed observation accepted");
        }
        foreach (var invalid in new[] { new[]{view}, new[]{new Step{op="viewRows"}}, new[]{link,view}, new[]{new Step { op="viewRows", snapshot="old" }},
            new[]{new Step { op="draft",row="v.invalid",name="Placeholder",key="1",expect="",text="x" }},
            new[]{new Step { op="click",row="v.invalid",key="1" }} })
        {
            batch.steps=invalid;
            var refused=Json.Deserialize<Reply>(Session.Execute(batch,null,ref retained));
            Check(!refused.ok && refused.results.Count==0 && hit<0,"Background, cached or mixed renderer action accepted");
        }
        var missing = Json.Deserialize<Delta>(Json.Serialize(Rows.Refresh(root,pid,handle,windowToken,guard.steps,ref retained)));
        Check(!missing.verified && missing.rows.Length == 0 && retained == null, "Missing baseline accepted");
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
        Console.WriteLine("Testing local lookup and event-driven comparisons on the isolated fixture");
        CheckChanges(window, handle, process, windowToken);
        CheckDraft(window, process.ProcessName, windowToken);
        CheckMenuPolicy();
        CheckWindows(window, process.ProcessName, windowToken);
        CheckPolicy();
        CheckButton();
        CheckPreview(window);
    }

    static void CheckPreview(Form owner)
    {
        var area = new Rectangle(Point.Empty,new Size(Math.Min(1920,SystemInformation.VirtualScreen.Width),
            Math.Min(1032,SystemInformation.VirtualScreen.Height)));
        Form form = null;
        var handle = (IntPtr)owner.Invoke(new Func<IntPtr>(()=>{
            form = new Form { FormBorderStyle=FormBorderStyle.None, StartPosition=FormStartPosition.Manual,
                Location=SystemInformation.VirtualScreen.Location, ClientSize=area.Size, ShowInTaskbar=false,
                AutoScaleMode=AutoScaleMode.None, BackColor=Color.White };
            form.Controls.Add(new TextBox { Text="fixture", UseSystemPasswordChar=true, AutoSize=false,
                Bounds=new Rectangle(80,130,230,48) });
            form.Controls.Add(new Label { Bounds=new Rectangle(350,210,150,90),BackColor=Color.RoyalBlue });
            form.Show();
            form.Refresh();
            return form.Handle;
        }));
        try
        {
            var pid = Process.GetCurrentProcess().Id;
            var target = new Desktop.Target { Handle=handle,Owner=pid,Started=Desktop.RequireOwnerStart(pid) };
            var frame = Vision.Geometry(handle);
            area = Desktop.PreviewArea(target,Desktop.CropBounds(null,frame,true));
            var blocked = new Rectangle(area.X+20,area.Y+280,160,60);
            var visible = Vision.Uncovered(area,new[] {blocked});
            // On an inactive desktop the first composited frame can still be
            // black after WinForms Refresh. Let this new fixture finish painting.
            System.Threading.Tasks.Task.Delay(300).Wait();
            var clock = Stopwatch.StartNew();
            var result = Vision.ReadCrop(target,area,frame,()=>{
                Check(frame.Diff(Vision.Geometry(handle)) == "stable", "Preview moved");
            },visible,true,verifyFrame:true,preview:true);
            long elapsed = clock.ElapsedMilliseconds;
            dynamic page = Json.DeserializeObject(Json.Serialize(result));
            using (var stream = new System.IO.MemoryStream(Convert.FromBase64String((string)page["pngBase64"])))
            using (var image = new Bitmap(stream))
            {
                Func<int,int,int> color = (x,y)=>image.GetPixel(x*image.Width/area.Width,y*image.Height/area.Height).ToArgb();
                Check(page["masked"] && page["readOnly"] && image.Size==Vision.PreviewSize(area.Size) &&
                    color(110,140)==Color.Black.ToArgb() && color(56,302)==Color.Black.ToArgb() &&
                    color(420,243)==Color.RoyalBlue.ToArgb() && color(300,350)==Color.White.ToArgb(),"Wrong preview colors");
            }
            Console.WriteLine("PASS isolated {0}x{1} preview {2}ms, two mask passes {3}ms, password, clipped overlay and control pixels",
                area.Width,area.Height,elapsed,page["protectionMs"]);
            var part = new Rectangle(area.X+342,area.Y+207,164,96);
            var binding = new Vision.Reading { Area=part, Image=new Desktop.ImageBinding() };
            int rechecks = 0;
            Func<Rectangle[],object> read = parts=>Vision.ReadCrop(target,part,frame,()=>{},parts,true,
                verifyFrame:true,binding:binding,rebind:()=>rechecks++);
            var approved = new[]{part};
            var initial = Json.Serialize(read(approved));
            Check(binding.Pixels.Length == 32 && initial.Contains("pngBase64") && !initial.Contains("Pixels"),"Missing image proof");
            read(approved);
            Reject(()=>read(new[]{new Rectangle(part.X,part.Y,80,40)}));
            owner.Invoke(new Action(()=>{form.Controls[1].BackColor=Color.Orange;form.Refresh();}));
            Reject(()=>read(approved));
            Check(rechecks==2,"Changed or masked image reached final recheck");
            var field = new Rectangle(area.X+76,area.Y+126,243,60);
            Reject(()=>Vision.ReadCrop(target,field,frame,()=>{},new[]{field},true,verifyFrame:true,
                binding:new Vision.Reading { Area=field }));
            foreach (string op in new[]{"imageInfo","clickImage"})
                Check(Session.BudgetMs(new Request { steps=new[]{new Step { op=op }} })==90000,"Image deadline");
            string id;
            var receipt = Rows.RegionReceipt(target.Token,binding,out id);
            Reject(()=>receipt.TakeRegion(target.Token,id));
            Reject(()=>receipt.TakeRegion(target.Token,id,true));
            receipt = Rows.RegionReceipt(target.Token,binding,out id);
            Reject(()=>receipt.TakeRegion("other",id,true));
            receipt = Rows.RegionReceipt(target.Token,binding,out id);
            Check(receipt.TakeRegion(target.Token,id,true)==binding,"Image receipt mismatch");
            Reject(()=>receipt.TakeRegion(target.Token,id,true));
            receipt = Rows.RegionReceipt(target.Token,binding,out id);
            var invalid = new Request { app="fixture",window=target.Token,rect=new[]{1,1,35,25},
                steps=new[]{new Step { op="clickImage",snapshot=id }} };
            Check(!Json.Deserialize<Reply>(Session.Execute(invalid,null,ref receipt)).ok && receipt==null,"Click accepted new coordinates");
            Console.WriteLine("PASS image SHA-256, two protection passes, changed pixels, masked field, overlay, wrong operation/window, coordinates and replay rejected");
        }
        finally { owner.Invoke(new Action(()=>form.Close())); }
    }

    static void CheckChanges(Form window, IntPtr handle, Process process, string token)
    {
        var query = new Request { app = process.ProcessName, window = token };
        Rows snapshot = null;
        Func<Step[], Reply> send = steps => {
            query.steps = steps;
            return Json.Deserialize<Reply>(Session.Execute(query, null, ref snapshot));
        };
        Func<Step[], string> run = steps => {
            var reply = send(steps);
#if LOCAL_DESKTOP
            if (steps.Last().op == "waitChanges" && reply.results.Count == steps.Length &&
                !Json.Deserialize<Delta>(Json.Serialize(reply.results.Last())).verified)
            {
                Check(!reply.ok && reply.error.Contains("not verified"), "Unverified change allowed the queue to continue");
                return Json.Serialize(reply.results.Last());
            }
#endif
            Check(reply.ok && reply.results.Count == steps.Length, reply.error ?? "Incomplete batch");
            return Json.Serialize(reply.results.Last());
        };
        var clock = new Stopwatch();
        Page page = null;
        var read = new Step { op = "read", name = "Open", type = "Button" };
        long[] full = new long[5], local = new long[5], action = new long[5];
        for (int i = 0; i < full.Length; i++)
        {
            clock.Restart();
            page = Json.Deserialize<Page>(run(new[] { new Step { op = "rows", text = "Record 20" } }));
            full[i] = clock.ElapsedMilliseconds;
            read.row = page.rows.Single().row;
            var saved = snapshot;
            clock.Restart();
            string replyText = run(new[] { read });
            local[i] = clock.ElapsedMilliseconds;
            Check(replyText.Contains("subtree") && replyText.Contains("Open") && snapshot == saved, "Missing live subtree read");
            var actionStep = new Step { op = "click", row = read.row, name = read.name, type = read.type };
            clock.Restart();
            var branch = saved.TryBranch(UI.FromHandle(handle), process.Id, token, actionStep);
            Check(branch != null && branch.Resolve(actionStep).Invokable, "Live target revalidation unavailable");
            action[i] = clock.ElapsedMilliseconds;
        }
        Console.WriteLine("Same fixture full rows / live branch (ms): {0} / {1}", String.Join(",", full), String.Join(",", local));
        Console.WriteLine("Fresh action branch with live target, no input (ms): {0}", String.Join(",", action));
        var row = page.rows.Single();
        var before = snapshot;
        Check(!before.Matches(token + "1", page.snapshot), "Window binding lost");
        var root = UI.FromHandle(handle);
        var target = new Desktop.Target { Handle = handle, Owner = process.Id, Started = process.StartTime.ToFileTimeUtc() };
        var wait = new Step { op = "waitChanges", snapshot = page.snapshot, waitMs = 0, expect = "Updated" };
#if LOCAL_DESKTOP
        wait.waitMs = 5000; // Already changed before subscribing. Do not wait for another event.
        clock.Restart();
#endif
        var panel = (Panel)window.Invoke(new Func<Control>(() => window.Controls["nested"]));
        window.Invoke(new Action(() => panel.Controls[0].Text = "Updated"));
        Check(before.TryRead(root, process.Id, token, read) == null, "Updated row accepted locally");
        Check(before.TryBranch(root, process.Id, token, read) == null, "Updated row accepted as live target");
        var delta = Json.Deserialize<Delta>(run(new[] { wait }));
#if LOCAL_DESKTOP
        Check(clock.ElapsedMilliseconds < wait.waitMs, "Local batch waited for an event after the change");
        Console.WriteLine("PASS immediate local verification in {0} ms with 5000 ms budget", clock.ElapsedMilliseconds);
#endif
        Check(!delta.notified && delta.changed && delta.verified && delta.total == 1 && delta.scans == 1 &&
            delta.removed.Single() == row.row && delta.rows.Single().cells.Any(c => c.name == "Updated") &&
            delta.snapshot != page.snapshot, "Missed change without an event");
        Check(!send(new[] { read }).ok, "Old row accepted after live fallback");
        var live = Json.Deserialize<Page>(run(new[] { new Step { op = "rows", text = "Updated" } }));
        read.row = live.rows.Single().row;
        using (var watch = new Rows.Watch(root, 600))
        {
            window.Invoke(new Action(() => panel.Controls[0].Text = "Confirmed"));
            var prior = snapshot;
            delta = Json.Deserialize<Delta>(Json.Serialize(watch.Compare(target, prior,
                new Step { text = "Confirm", expect = "Confirmed" }, out snapshot)));
            Check(delta.changed && delta.verified && delta.total == 1 && delta.removed.Length == 0, "Event/live read mismatch");
            Console.WriteLine("UIA fixture notification={0}, scans={1}", delta.notified, delta.scans);
        }
        wait.snapshot = delta.snapshot;
        wait.waitMs = 50;
        delta = Json.Deserialize<Delta>(run(new[] { wait }));
        Check(!delta.changed && !delta.verified && delta.rows.Length == 0 && delta.removed.Length == 0,
            "Unchanged timeout claimed verification");
        wait.snapshot = delta.snapshot;
        wait.waitMs = 0;
        wait.limit = 1;
        var original = snapshot;
        var stable = Json.Deserialize<Page>(Json.Serialize(original.Page(new Step { text = "Confirmed" }))).rows.Single();
        var probe = new[] { new Step { op = "refreshRows", row=stable.row,
            key=stable.cells.Single(c=>c.name=="Field 2 20").key } };
        var copy = original;
        var success = Json.Deserialize<Delta>(Json.Serialize(Rows.Refresh(root,process.Id,handle,token,probe,ref copy)));
        Check(success.verified && success.rows.Single().row == stable.row && copy == original, "Native live refresh failed");
        var wrong = Json.Serialize(Rows.Refresh(root,process.Id,handle,token+"1",probe,ref copy));
        Check(wrong.Contains("baseline_unavailable") && copy == null, "Cross-window refresh accepted");
        window.Invoke(new Action(() => {
            panel.Controls[0].Text = "API key";
            panel.Controls[1].Text = "sensitive-sample";
        }));
        copy = original;
        var hidden = Json.Serialize(Rows.Refresh(root,process.Id,handle,token,probe,ref copy));
        Check(!hidden.Contains("sensitive-sample") && hidden.Contains("missing_or_protected") && copy == null,
            "Changed confidential neighbor exposed");
        window.Invoke(new Action(() => window.Controls.SetChildIndex(panel, 0)));
        read.row = Json.Deserialize<Page>(Json.Serialize(original.Page(new Step { text = "Confirmed" }))).rows.Single().row;
        Check(original.TryRead(root, process.Id, token, read) == null, "Reordered subtree accepted");
        var result = run(new[] { wait });
        delta = Json.Deserialize<Delta>(result);
        Check(!result.Contains("sensitive-sample") && !delta.verified && delta.changed && delta.truncated &&
            delta.removedTotal > 1 && delta.removed.Length == 1 && delta.rows.Length <= 1, "Delta privacy or limit");
        Check(!run(new[] { new Step { op = "rows", snapshot = delta.snapshot } }).Contains("sensitive-sample"), "Cached secret");
        var invalid = new Step { op = "waitChanges", waitMs = 10001 };
        var click = new Step { op = "click", row = read.row, name = "Open" };
        Check(!send(new[] { click, invalid }).ok && !send(new[] { wait, click }).ok &&
            !send(new[] { new Step { op = "status", waitMs = 10001 } }).ok &&
            !send(new[] { new Step { op = "rows", waitMs = 1 } }).ok && !send(new[] { click, wait }).ok &&
            !send(new[] { wait }).ok && hit == 21, "Invalid wait batch accepted");
        wait.snapshot = null;
        wait.waitMs = 10000;
        Check(Session.BudgetMs(new Request { steps = new[] { click, wait } }) == 100000, "Wait budget");
        wait.waitMs = 0;
        delta = Json.Deserialize<Delta>(run(new[] { new Step { op = "rows" }, wait }));
        Check(!delta.changed && !delta.verified, "Unchanged batch verified");
        Console.WriteLine("PASS live branch, changed and replaced rows, delta privacy, event fallback, bounded batches");
    }

    static void CheckDraft(Form window, string app, string token)
    {
        const string text = "中文，测试 Hello 9950！A+B / 3.14。";
        var step = new Step { op = "draft", row = "test", key = "2.1", name = "请输入", text = text, expect = "" };
        Desktop.ValidateDraft(step);
        Check(Desktop.WebId(new[] { 42, 12, 4, 1, 7, 10 }, false) &&
            Desktop.WebId(new[] { 42, 12, 4, 0, 0, 30 }, true) &&
            !Desktop.WebId(new[] { 42, 12, 4, 1, 7, 10 }, true) &&
            !Desktop.WebId(new[] { 42, 12, 4, 0, 0, 30 }, false) &&
            !Desktop.WebId(new[] { 42, 12, 4, 0, 7, 10 }, true) &&
            !Desktop.WebId(new[] { 42, 0, 4, 1, 7, 10 }, false), "Chromium UIA identity confusion");
        foreach (var bad in new[] { "\r", "a\nb", "a\tb", "x\u2028y", "x\ud800", "密码", "", new string('字', 1025) })
        {
            step.text = bad;
            try { Desktop.ValidateDraft(step); throw new Exception("Unsafe draft accepted"); }
            catch (ArgumentException) { }
        }
        step.text = text;
        Rows snapshot = null;
        var query = new Request { app = app, window = token, steps = new[] { step, new Step { op = "click", name = "Open" } } };
        var reply = Json.Deserialize<Reply>(Session.Execute(query, null, ref snapshot));
        Check(!reply.ok && reply.results.Count == 0, "Mixed draft batch accepted");
        int writes = 0;
        string existing = "existing";
        Action<bool> ok = focused => { };
        Action nop = () => { };
        Action<string> write = v => { writes++; existing = v; };
        Reject(() => Desktop.FillDraft(text, nop, ok, () => existing, write, nop));
        existing = "";
        Reject(() => Desktop.FillDraft(text, () => existing = "changed", ok, () => existing, write, nop));
        Reject(() => Desktop.FillDraft(text, nop, focused => { if (focused) throw new InvalidOperationException(); }, () => "", write, nop));
        Check(writes == 0, "Overwrote draft or wrote without focus");
        Reject(() => Desktop.FillDraft(text, nop, ok, () => "", v => { writes++; throw new TimeoutException(); }, nop));
        Check(writes == 1, "Replayed timed out draft");
        Reject(() => Desktop.FillDraft(text, nop, ok, () => "", write, nop));
        Check(writes == 2, "Replayed after readback mismatch");
        var edit = (TextBox)window.Invoke(new Func<TextBox>(() => {
            var box = new TextBox { Bounds = new Rectangle(700, 98, 125, 22), AccessibleName = "Fixture only" };
            window.Controls.Add(box);
            return box;
        }));
        var handle = (IntPtr)window.Invoke(new Func<IntPtr>(() => edit.Handle));
        var element = UI.FromHandle(handle);
        var value = (System.Windows.Automation.ValuePattern)element.GetCurrentPattern(System.Windows.Automation.ValuePattern.Pattern);
        var written = Desktop.FillDraft(text, () => window.Invoke(new Action(() => edit.Focus())), focused => {
            if (focused && !(bool)window.Invoke(new Func<bool>(() => edit.Focused))) throw new InvalidOperationException("Fixture focus lost");
        }, () => value.Current.Value, value.SetValue, nop);
        Check(value.Current.Value == text && Json.Serialize(written).Contains(text), "Exact UIA draft readback");
        Reject(() => Desktop.FillDraft("change", nop, ok, () => value.Current.Value, value.SetValue, nop));
        Check(value.Current.Value == text, "Overwrote nonempty draft");
        window.Invoke(new Action(edit.Dispose));
        Console.WriteLine("PASS isolated UIA mixed Unicode draft readback, occupied editor, focus loss, timeout, no replay");
    }

    static void CheckMenuPolicy()
    {
        var active = new Desktop.WindowState { unlocked = true, foreground = true, minimized = false, last = 9, idleSeconds = 60 };
        Check(Desktop.RequireIdle(active, false, null) == 9 && Desktop.RequireIdle(active, false, 9) == 9, "60s idle");
        Reject(() => Desktop.RequireIdle(active, false, 8));
        Reject(() => Desktop.RequireIdle(active, true, 9));
        active.idleSeconds = 59;
        Reject(() => Desktop.RequireIdle(active, false, null));
        active.idleSeconds = null;
        Reject(() => Desktop.RequireIdle(active, false, null));
        active.idleSeconds = 65;
        active.foreground = false;
        Reject(() => Desktop.RequireIdle(active, false, null));
        active.foreground = true;
        active.unlocked = false;
        Reject(() => Desktop.RequireIdle(active, false, null));
        active.unlocked = true;
        active.minimized = true;
        Reject(() => Desktop.RequireIdle(active, false, null));
        Reject(() => Desktop.Center(new Rows.Cell { Original = new System.Windows.Rect(0, 0, 10, 20),
            Bounds = new System.Windows.Rect(0, 0, 10, 15) }));
        var step = new Step { op = "hover", row = "known", key = "2.3", name = "更多操作" };
        Desktop.ValidateMenu(step);
        Check(Session.BudgetMs(new Request { steps = new[] { step } }) == 93000, "Hover budget");
        Action<Action> invalid = check => {
            try { check(); }
            catch (ArgumentException) { return; }
            throw new Exception("Unsafe menu or diagnostic accepted");
        };
        step.waitMs = 3001;
        invalid(() => Desktop.ValidateMenu(step));
        step.waitMs = null;
        step.op = "clickMenu";
        invalid(() => Desktop.ValidateMenu(step));
        step.snapshot = "receipt";
        Desktop.ValidateMenu(step);
        step.key = null;
        invalid(() => Desktop.ValidateMenu(step));
        step.op = "editorInfo";
        step.key = "2.3";
        invalid(() => Desktop.ValidateDraft(step));
        step.snapshot = null;
        Desktop.ValidateDraft(step);
        step.text = "input";
        invalid(() => Desktop.ValidateDraft(step));
        var checkTab = new Step { op = "hitInfo", name = "Schedule" };
        var checkField = new Step { op = "editorInfo", name = "Notes" };
        Desktop.ValidateDraft(checkTab);
        Desktop.ValidateDraft(checkField);
        Check(Session.BudgetMs(new Request { steps = new[] { checkTab, checkField } }) == 90000, "Diagnostic budget");
        checkTab.key = "1.2";
        invalid(() => Desktop.ValidateDraft(checkTab));
        checkField.op = "draft"; checkField.text = "text"; checkField.expect = "";
        invalid(() => Desktop.ValidateDraft(checkField));
        checkField.op = "focusDraft";
        invalid(() => Desktop.ValidateDraft(checkField));
        checkField.row = "row"; checkField.key = "2.1";
        invalid(() => Desktop.ValidateDraft(checkField));
        checkField.text = null;
        Desktop.ValidateDraft(checkField);
        Check(Session.BudgetMs(new Request { steps = new[] { checkField } }) == 90000, "Focus budget");
        checkField.expect = null;
        invalid(() => Desktop.ValidateDraft(checkField));
        var prefix = new Step { op = "draftPrefix", row = "r", key = "1.2", expect = "测试" };
        Desktop.ValidatePrefix(prefix);
        Check(Session.BudgetMs(new Request { steps = new[] { prefix } }) == 90000, "Prefix diagnostic budget");
        prefix.text = "测试 next";
        invalid(() => Desktop.ValidatePrefix(prefix));
        prefix.op = "continueDraft";
        invalid(() => Desktop.ValidatePrefix(prefix));
        prefix.snapshot = "receipt";
        Desktop.ValidatePrefix(prefix);
        Check(Session.BudgetMs(new Request { steps = new[] { prefix } }) == 90000, "Continuation budget");
        foreach (var bad in new[] { "测试", "next", "测试\r", "测试密码", "测试\ud800" })
        {
            prefix.text = bad;
            invalid(() => Desktop.ValidatePrefix(prefix));
        }
        prefix.text = "测试 next";
        prefix.expect = "";
        invalid(() => Desktop.ValidatePrefix(prefix));
        Console.WriteLine("PASS menu idle, foreground, lock, user takeover, clipping, diagnostic and receipt validation");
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
        query.steps=new[]{new Step{op="status",waitMs=120}};
        var delay=Stopwatch.StartNew();
        var waited=state();
        Check(Session.BudgetMs(query)==15120 && !waited.activated && !waited.maximized.GetValueOrDefault() &&
            (initial.foreground==true || delay.ElapsedMilliseconds>=105),"Missing passive foreground recheck");
        foreach(var invalid in new[]{new Step{op="activate",waitMs=100},new Step{op="maximize",waitMs=100},
            new Step{op="status",waitMs=-1},new Step{op="status",waitMs=10001}})
        {
            query.steps=new[]{invalid};
            Check(!send().ok,"Invalid focus wait accepted");
        }
        query.steps=new[]{new Step{op="observeRows",expect="Overview",text="Item"}};
        var observed=send();
        Check(observed.ok && snapshot==null && !Json.Deserialize<Delta>(Json.Serialize(observed.results.Single())).verified &&
            !Json.Serialize(observed.results).Contains("Record"),"Unbound provider leaked window contents");
        query.steps = new[] { new Step { op = "controls" } };
        if (initial.foreground == false) Check(!send().ok, "OpenSky scanned a background window");
        query.steps = new[] { new Step { op = "click", name = "Open", control = "invalid", row = "row" } };
        Check(!send().ok, "Mixed row and button selectors");
        query.steps = new[] { new Step { op = "activate", minIdleSeconds = 59 } };
        Check(!send().ok, "Shortened idle policy");
        query.steps = new[] { new Step { op = "maximize", minIdleSeconds = 59 } };
        Check(!send().ok, "Shortened maximize idle policy");
        query.steps = new[] { new Step { op = "maximize" }, new Step { op = "maximize" } };
        Check(!send().ok, "Chained maximize");
        query.steps = new[] { new Step { op = "maximize" } };
        if (initial.foreground == false) Check(state().reason == "not_foreground", "Background maximize");
        query.window = token + "0";
        Check(state().reason == "window_changed", "Stale maximize");
        query.window = token;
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
        query.steps=new[]{new Step{op="observeRows",expect="Overview",text="Item"}};
        Check(!send().ok,"Minimized observation accepted");
        query.steps = new[] { new Step { op = "maximize" } };
        Check(state().reason == "minimized", "Restored minimized window");
        query.steps = new[] { new Step { op = "controls" } };
        Check(!send().ok, "Discovery in a minimized window");
        window.Invoke(new Action(() => ShowWindow(window.Handle, 4)));
        query.steps = new[] { new Step { op = "status" } };
        Check(state().minimized == false, "Show without activation failed");
        window.Invoke(new Action(window.Hide));
        query.steps = null; query.window = null; query.includeMinimized = true;
        var hidden = send();
        Check(hidden.ok && !Json.Serialize(hidden.results).Contains(token),"Tray-like hidden window still discoverable");
        window.Invoke(new Action(window.Show));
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
        var recent = new Desktop.InputObservation("press", 12, 23);
        already.inputObservation = recent.Describe(23);
        Check(recent.Relation(23) == "changed_during_action" && recent.Relation(24) == "changed_since_action" &&
            recent.Delivery(23) == "local_input_observed" && recent.Delivery(24) == "local_input_observed" &&
            recent.Relation(null) == "unknown" && new Desktop.InputObservation("click",null,23).Relation(23) == "unknown" &&
            new Desktop.InputObservation("scroll",1,1).Relation(1) == "no_change_observed" &&
            new Desktop.InputObservation("scroll",1,1).Delivery(1) == "local_input_not_observed" &&
            new Desktop.InputObservation("press",1,2,false).Delivery(2) == "foreground_changed" &&
            new Desktop.InputObservation("scroll",UInt32.MaxValue,0).Relation(0) == "changed_during_action" &&
            !Json.Serialize(already.inputObservation).Contains("23") && already.idleRemainingSeconds == 60 &&
            input(59).idleRemainingSeconds == 1 && input(null).idleRemainingSeconds == null && ready.idleRemainingSeconds == 0,
            "Input timing mistaken for provenance");
        Reject(() => Desktop.RequireIdle(already,false,null));
        Console.WriteLine("PASS idle countdown, coincident, later, missing, unchanged and wraparound samples, still blocked");
#if !LOCAL_DESKTOP
        var front = new IntPtr(12);
        Check(Desktop.LaunchReady(1,1,60001,true,false,front,front) &&
            !Desktop.LaunchReady(1,1,60000,true,false,front,front) && !Desktop.LaunchReady(1,1,61000,false,false,front,front) &&
            !Desktop.LaunchReady(1,1,61000,true,true,front,front) && !Desktop.LaunchReady(1,2,61000,true,false,front,front) &&
            !Desktop.LaunchReady(1,1,61000,true,false,front,new IntPtr(13)), "Unsafe application launch");
        var signed = System.IO.Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles),"nodejs","node.exe");
        string sha, signer;
        using (var file = System.IO.File.OpenRead(signed))
        using (var hash = System.Security.Cryptography.SHA256.Create())
            sha = BitConverter.ToString(hash.ComputeHash(file)).Replace("-", "");
        using (var cert = System.Security.Cryptography.X509Certificates.X509Certificate.CreateFromSignedFile(signed))
            signer = cert.GetCertHashString();
        using (var file = Desktop.PinnedFile(signed,sha,signer)) Check(file.Length>0,"No verified image");
        Reject(() => Desktop.PinnedFile(signed,"bad",signer));
        Reject(() => Desktop.PinnedFile(signed,sha,"bad"));
        Rows unused = null;
        var injected = new Request { open=Desktop.InstalledApp+" --extra" };
        Check(!Json.Deserialize<Reply>(Session.Execute(injected,null,ref unused)).ok,"Unexpected command arguments accepted");
        Console.WriteLine("PASS installed image and signer pins, wrong signature/hash, foreign arguments, idle and handover guards. No launch");
#endif
        var minimized = input(61);
        minimized.minimized = true;
        var locked = new Desktop.WindowState { unlocked = false, reason = "locked" };
        var invalid = new Desktop.Target { Handle = already.front };
        Func<Desktop.WindowState,string> refused = s => Json.Serialize(Desktop.Maximize(invalid, () => s));
        Check(refused(locked).Contains("locked") && refused(already).Contains("user_active") &&
            refused(ready).Contains("not_foreground"), "Maximize guards");
        var moved = input(60);
        moved.front = new IntPtr(2);
        var changed = input(62);
        changed.last = 2;
        Desktop.CheckObservation(input(61),ready);
        foreach (var blocked in new[] { locked, moved, changed, minimized, already, input(null),
            input(5).Evaluate(false,false),input(65).Evaluate(false,false),input(66).Evaluate(true,true) })
            Reject(()=>Desktop.CheckObservation(blocked,ready));
        Console.WriteLine("PASS passive status and observation policy, lock, handover, clock, mixed and minimized refusals");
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
        Action<Desktop.WindowState,bool,bool,string> recovery = (after, allow, restore, next) => {
            int calls = requests, shows = restores;
            var status = after.reason;
            var result = run(restore ? new[] { minimized, minimized, ready, after } : new[] { ready, ready, after },allow);
            dynamic wire = Json.DeserializeObject(Json.Serialize(result));
            var hint = wire["activationRecovery"];
            Check(requests == calls+1 && restores == shows+(restore ? 1 : 0) && !wire["activated"] &&
                wire["reason"] == (allow ? "foreground_not_confirmed" : "foreground_denied") &&
                hint.Count == 4 && hint["next"] == next && hint["statusReason"] == status &&
                hint["restored"] == restore && !hint["replay"] && !wire.ContainsKey("front") && !wire.ContainsKey("last"),
                "Invalid foreground recovery " + status);
        };
        recovery(input(62),false,false,"wait_for_foreground");
        recovery(input(61),false,true,"wait_for_foreground");
        recovery(input(61),true,false,"check_status");
        recovery(input(2),false,false,"wait_for_idle");
        recovery(input(62).Evaluate(true,true),false,false,"wait_for_idle");
        recovery(new Desktop.WindowState { unlocked=false, reason="locked" },false,false,"wait_for_unlock");
        recovery(new Desktop.WindowState { reason="window_changed" },true,false,"rediscover_window");
        recovery(new Desktop.WindowState { reason="desktop_unavailable" },false,false,"check_status");
        var concurrent = input(0);
        concurrent.foreground = true;
        recovery(concurrent.Evaluate(true,false),false,false,"wait_for_idle");
        var success = run(new[] { minimized, minimized, ready, already }, true);
        Check(success.activated && success.activationRecovery == null && restores == 3 && requests == 10,
            "Expected one confirmed activation");
        Console.WriteLine("PASS activationRecovery denial, restore, unconfirmed, concurrent input, lock and window change");
        Console.WriteLine("PASS offline activation policy, idle boundary, rechecks, no replay");
        var source = new Desktop.TabStop { Id = new[] { 1 }, Role="Button",Label="Details" };
        string receipt;
        var ticket=Rows.FocusReceipt("fixture",source,out receipt);
        Check(ticket.TakeFocus("fixture",receipt)==source,"Cannot spend focus receipt");
        Reject(()=>ticket.TakeFocus("fixture",receipt));
        ticket=Rows.FocusReceipt("fixture",source,out receipt);
        Reject(()=>ticket.TakeFocus("other",receipt));
        Reject(()=>ticket.TakeFocus("fixture",receipt));
        Desktop.ValidateNavigation(new Step{op="focusInfo",name="Details"});
        foreach (string key in new[]{"tab","shift+tab"}) Desktop.ValidateNavigation(new Step{op="press",name="Details",text=key,snapshot=receipt});
        foreach (string key in new[]{"enter","ctrl+tab","tab ",null})
        {
            try { Desktop.ValidateNavigation(new Step{op="press",name="Details",text=key,snapshot=receipt}); }
            catch (ArgumentException) {continue;}
            throw new Exception("Unsafe navigation key accepted");
        }
        int sends=0;
        Reject(()=>Desktop.NavigateOnce(source,()=>source,()=>{sends++;throw new TimeoutException();},()=>source));
        var stationary=Desktop.NavigateOnce(source,()=>source,()=>sends++,()=>source);
        Check(sends==2 && Json.Serialize(stationary).Contains("focus_unconfirmed"),"Replayed or misreported navigation");
        Console.WriteLine("PASS navigation keys, one-use receipt, timeout, unchanged focus");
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

    static void CheckCropStyles(IntPtr owner, Point origin)
    {
        const uint Layered = 0x80000, Transparent = 0x20, NoActivate = 0x08000000, ToolWindow = 0x80;
        const uint Popup = 0x80000000, Visible = 0x10000000, WhiteRect = 6, Alpha = 2, ColorKey = 1;
        Check(Desktop.CropStyle(owner) == "opaque", "Ordinary client rejected");
        foreach (var style in new[] { Layered, Layered | Transparent })
        {
            // A solid SS_WHITERECT popup on the same private desktop. No pixel reads.
            var window = CreateWindowEx(style | NoActivate | ToolWindow, "STATIC", "", Popup | Visible | WhiteRect,
                origin.X, origin.Y, 80, 12, owner, IntPtr.Zero, IntPtr.Zero, IntPtr.Zero);
            Check(window != IntPtr.Zero, "Cannot create layered fixture: " + Marshal.GetLastWin32Error());
            try
            {
                Action<byte, uint, string> expect = (alpha, flags, expected) => {
                    Check(SetLayeredWindowAttributes(window, 0x00ffffff, alpha, flags),
                        "Cannot update layered fixture: " + Marshal.GetLastWin32Error());
                    var actual = Desktop.CropStyle(window);
                    Check(actual == expected, "Expected crop style " + expected + ", got " + actual);
                };
                if ((style & Transparent) != 0) expect(255, Alpha, "transparent");
                else
                {
                    Check(Desktop.CropStyle(window) == "layered_unverified", "Uninitialized layered window accepted");
                    expect(128, Alpha, "layered_alpha");
                    expect(255, Alpha, "layered_opaque");
                    expect(255, Alpha | ColorKey, "layered_color_key");
                }
            }
            finally { Check(DestroyWindow(window), "Could not release layered fixture"); }
        }
        Console.WriteLine("PASS native crop styles, opaque, unverified, alpha, layered opaque, color key, transparent");
    }

    // Exercise native hit testing on the fixture desktop with synthetic input state.
    static void CheckPoints(Form form, IntPtr handle)
    {
        var frame = Vision.Geometry(handle);
        Check(frame.Diff(null) == "unknown" && frame.Diff(Vision.Geometry(handle)) == "stable", "Unstable frame");
        var changed = Vision.Geometry(handle);
        changed.dpi++;
        Check(changed.Diff(frame) == "dpi_changed", "Missed DPI change");
        changed.monitor[2]++;
        Check(changed.Diff(frame) == "resolution_changed", "Missed resolution change");
        var area = Desktop.CropBounds(new[] { frame.client[0]+10,frame.client[1]+10,120,60 }, frame);
        Check(area.Size == new Size(120,60), "Crop size");
        foreach (var op in new[] { "crop", "cropVisible", "cropInfo", "preview" })
            Check(Session.BudgetMs(new Request { steps = new[] { new Step { op = op } } }) ==
                (op == "cropInfo" ? 15000 : 45000), "Crop deadline");
        Reject(() => Desktop.CropBounds(new[] { frame.client[0]-15,frame.client[1]+10,120,60 },frame));
        try { Desktop.CropBounds(new[] { 0,0,1280,720 },frame); throw new Exception("Oversize crop"); }
        catch (ArgumentException) { }
        var desktop = new Vision.Frame { dpi=96, client=new[] {0,0,1920,1032}, monitor=new[] {0,0,1920,1080} };
        var entire = Desktop.CropBounds(null,desktop,true);
        var small = Vision.PreviewSize(entire.Size);
        Check(entire.Size == new Size(1920,1032) && small.Width*small.Height <= 400000 && small.Width <= 960 &&
            Math.Abs(small.Width*1032/1920-small.Height) <= 1,"Invalid preview mapping");
        try { Desktop.CropBounds(desktop.client,desktop,true); throw new Exception("Preview accepted arbitrary coordinates"); }
        catch (ArgumentException) { }
        desktop.client[0]++;
        Reject(()=>Desktop.CropBounds(null,desktop,true));
        desktop.client = new[] {0,0,4096,4096};
        Reject(()=>Desktop.CropBounds(null,desktop,true));
        Console.WriteLine("PASS preview dimensions, input and off-monitor rejection");
        var before = new Point(5, 5);
        var state = new Desktop.WindowState { unlocked = true, foreground = true, minimized = false, last = 2, idleSeconds = 110 };
        Check(Desktop.CropState(state,2,false) == null && Desktop.CropState(state,1,false) == "input_changed" &&
            Desktop.CropState(state,2,true) == "input_held", "Incorrect crop input decision");
        state.unlocked = false;
        Check(Desktop.CropState(state,2,false) == "locked", "Locked crop");
        state.unlocked = true;
        state.foreground = false;
        Check(Desktop.CropState(state,2,false) == "not_foreground", "Background crop");
        var covered = form.PointToScreen(new Point(60, 40));
        var clear = form.PointToScreen(new Point(310, 40));
        CheckCropStyles(handle, covered);
        Action<Point, Point?, bool, string> expect = (at, current, held, expected) => {
            string actual = Vision.PointFailure(handle, at, before, current, held);
            Check(actual == expected, "Expected " + (expected ?? "clear") + ", got " + (actual ?? "clear"));
        };
        expect(covered, before, false, null);
        expect(clear, null, false, "pointer_unavailable");
        expect(clear, new Point(6, 5), false, "pointer_moved");
        expect(clear, before, true, "input_held");
        expect(new Point(SystemInformation.VirtualScreen.Left - 1, clear.Y), before, false, "off_screen");
        using (var overlay = new Form { FormBorderStyle = FormBorderStyle.None, StartPosition = FormStartPosition.Manual,
            Bounds = new Rectangle(covered.X - 20, covered.Y - 20, 40, 40), ShowInTaskbar = false, AutoScaleMode = AutoScaleMode.None })
        {
            overlay.Show(form);
            Check(Vision.Cover(handle,area) == "other_top_same_process", "Missed local overlay");
            var hits = new System.Collections.Generic.List<Vision.Obstruction>();
            var edge = new Rectangle(covered.X-40,covered.Y-15,50,30);
            Check(Vision.Cover(handle,edge,hits) == null && hits.Count == 1 && hits[0].relation == "other_top_same_process" &&
                hits[0].Box == Rectangle.Intersect(edge,overlay.Bounds), "Local overlay did not clip");
            var visible = Vision.Uncovered(edge,hits.Select(o => o.Box));
            Check(visible.Length == 1 && visible[0].Width == 20 && Vision.CheckVisibleParts(handle,visible) == null,
                "Wrong visible area");
            var previous = hits[0].Box;
            overlay.Left += 4;
            hits.Clear();
            Check(Vision.Cover(handle,edge,hits) == null && hits.Count == 1 && hits[0].Box != previous, "Moved overlay missed");
            expect(covered, before, false, "other_top_same_process");
            expect(clear, before, false, null);
        }
        expect(covered, before, false, null);
        Check(Vision.Cover(handle,area) == null, "Overlay remained");
        var cuts = new[] { new Rectangle(10,10,50,25), new Rectangle(40,20,40,30), new Rectangle(0,15,20,20) };
        var split = Vision.Uncovered(area,cuts);
        for (int x=area.Left; x<area.Right; x++) for (int y=area.Top; y<area.Bottom; y++)
            Check(split.Count(r => r.Contains(x,y)) == (cuts.Any(r => r.Contains(x,y)) ? 0 : 1), "Ambiguous or leaked pixel");
        Console.WriteLine("PASS native point, simulated pointer and input, off-screen, local overlay and recovery");
    }

    // Measure the provider without asking the interactive desktop for any state.
    static void Benchmark(Form form, IntPtr handle)
    {
        var root = UI.FromHandle(handle);
        int pid = Process.GetCurrentProcess().Id;
        var clock = new Stopwatch();
        Rows page = null;
        var step = new Step { op = "click", name = "Open", type = "Button" };
        for (int i = 0; i < 5; i++)
        {
            clock.Restart();
            page = Rows.Capture(root, pid, "fixture");
            var data = Json.Serialize(page.Page(new Step { limit = 200 }));
            var rows = Json.Deserialize<Page>(data).rows;
            Check(rows.Sum(l => l.cells.Length) > 80 && !data.Contains("sensitive-sample"), "Incomplete or unsafe read");
            step.row = rows.Single(r => r.cells.Any(c => c.name == "Record 20")).row;
            long total = clock.ElapsedMilliseconds;
            clock.Restart();
            var fresh = page.TryBranch(root, pid, "fixture", step);
            Check(fresh != null && fresh.Resolve(step).Invokable, "Live target missing");
            long local = clock.ElapsedMilliseconds;
            clock.Restart();
            Check(Json.Serialize(page.Page(new Step { offset = -3 })).Contains("Record 21"), "Tail missing");
            Console.WriteLine("{0} rows: full {1} ms, live action lookup {2} ms, snapshot tail {3} ms", rows.Length, total, local, clock.ElapsedMilliseconds);
        }
        form.Invoke(new Action(() => form.Controls["nested"].Controls[0].Text = "Changed"));
        Check(page.TryBranch(root, pid, "fixture", step) == null, "Stale lookup accepted");
        Reject(() => Rows.Capture(root, pid, "fixture", true).Resolve(step));
        CheckMenuPolicy();
        CheckPolicy();
    }

    static void Fixture(IntPtr desktop)
    {
        var form = new Form { FormBorderStyle = FormBorderStyle.None, StartPosition = FormStartPosition.Manual,
            Location = new Point(0, 0), ClientSize = new Size(850, 640), ShowInTaskbar = false, AutoScaleMode = AutoScaleMode.None };
        Label anchor = null;
        for (int i = 0; i < 22; i++)
        {
            int n = i, y = 2 + i * 26;
            Control parent = form;
            if (i == 20)
            {
                parent = new Panel { Name = "nested", Bounds = new Rectangle(0, y, 850, 25) };
                form.Controls.Add(parent);
                y = 0;
            }
            for (int j = 0; j < 4; j++)
            {
                var label = new ProviderLabel { Text = (j == 0 ? "Record " : "Field " + j + " ") + i };
                label.SetBounds(10 + j * 140, y, 130, 24);
                parent.Controls.Add(label);
                if (i == 21 && j == 0) anchor = label;
            }
            var button = new Button { Text = "Open" };
            button.SetBounds(580, y, 100, 24);
            button.Click += (s, e) => { hit = n; Clicked.Set(); };
            parent.Controls.Add(button);
            parent.Controls.Add(new Label { Text = "Open", Bounds = button.Bounds });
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
                    form.Invoke(new Action(() => CheckPoints(form, handle)));
                    if (benchmark) Benchmark(form, handle);
                    else
                    {
                        Run(form, handle, anchor);
                        DraftFixture.Run(desktop, SetThreadDesktop);
                    }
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
        benchmark = args.Length == 1 && args[0] == "--benchmark";
        var desktop = CreateDesktop("NearDesk-RowTest-" + Guid.NewGuid().ToString("N"),
            IntPtr.Zero, IntPtr.Zero, 0, 0x00df, IntPtr.Zero);
        if (desktop == IntPtr.Zero || !SetThreadDesktop(desktop))
        {
            Console.Error.WriteLine("Cannot isolate fixture: " + Marshal.GetLastWin32Error());
            return 2;
        }
        try
        {
            using (var timeout = new System.Threading.Timer(_ => Environment.Exit(2), null, slow ? 90000 : 50000, -1))
                Fixture(desktop);
        }
        catch (Exception e) { Console.Error.WriteLine(e.GetType().Name + " " + e.Message); }
        return failed;
    }
}
