// Optional build.cmd --test-web <SDK DLL directory>. No WebView2 dependency in production.
// Start the process on an isolated desktop before COM, WinForms or Chromium initialize.
using System;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Threading.Tasks;
using System.Web.Script.Serialization;
using System.Windows.Automation;
using System.Windows.Forms;
using Microsoft.Web.WebView2.Core;
using Microsoft.Web.WebView2.WinForms;
using UI = System.Windows.Automation.AutomationElement;
using Windows.Graphics.Imaging;
using System.Drawing;

internal static class WebDraftFixture
{
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern IntPtr CreateDesktop(string name, IntPtr device, IntPtr mode, int flags, int access, IntPtr security);
    [DllImport("user32.dll")] static extern IntPtr GetThreadDesktop(uint id);
    [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
    [DllImport("user32.dll")] static extern bool SetThreadDesktop(IntPtr h);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern bool GetUserObjectInformation(IntPtr handle, int index, StringBuilder buffer, int len, out int used);
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode)] static extern bool CreateProcess(string app, StringBuilder cmd, IntPtr pa, IntPtr ta, bool inherit, uint flags, IntPtr env, string cwd, ref Start si, out Info pi);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
    [DllImport("kernel32.dll")] static extern uint WaitForSingleObject(IntPtr h, uint ms);
    [DllImport("kernel32.dll")] static extern bool GetExitCodeProcess(IntPtr h, out uint code);
    [StructLayout(LayoutKind.Sequential, CharSet=CharSet.Unicode)] struct Start
    {
        public int size;
        public string reserved, desktop, title;
        public int x, y, w, h, xc, yc, fill, flags;
        public short show, reserved2;
        public IntPtr p, i, o, e;
    }
    [StructLayout(LayoutKind.Sequential)] struct Info { public IntPtr process, thread; public int pid, tid; }

    internal static int StartChild(string desktop, string path, TaskCompletionSource<int> done, string mode = "--picker")
    {
        var si = new Start { size = Marshal.SizeOf(typeof(Start)), desktop = desktop };
        var exe = Process.GetCurrentProcess().MainModule.FileName;
        Info pi;
        if (!CreateProcess(exe, new StringBuilder("\"" + exe + "\" " + mode + " " + desktop + " \"" + path + "\""), IntPtr.Zero,
            IntPtr.Zero, false, 0, IntPtr.Zero, AppDomain.CurrentDomain.BaseDirectory, ref si, out pi)) throw new Exception("Test child failed");
        CloseHandle(pi.thread);
        Task.Run(() => {
            uint code;
            try { done.SetResult(WaitForSingleObject(pi.process, 12000) == 0 && GetExitCodeProcess(pi.process, out code) ? (int)code : -1); }
            finally { CloseHandle(pi.process); }
        });
        return pi.pid;
    }

    static int Launch()
    {
        string name = "NDWeb-" + Guid.NewGuid().ToString("N");
        if (CreateDesktop(name, IntPtr.Zero, IntPtr.Zero, 0, 0xdf, IntPtr.Zero) == IntPtr.Zero) return 2;
        var si = new Start { size = Marshal.SizeOf(typeof(Start)), desktop = name };
        var exe = Process.GetCurrentProcess().MainModule.FileName;
        Info pi;
        if (!CreateProcess(exe, new StringBuilder("\"" + exe + "\" --fixture " + name), IntPtr.Zero, IntPtr.Zero,
            true, 0, IntPtr.Zero, AppDomain.CurrentDomain.BaseDirectory, ref si, out pi)) return 3;
        CloseHandle(pi.thread);
        uint code;
        try { return WaitForSingleObject(pi.process, 115000) == 0 && GetExitCodeProcess(pi.process, out code) ? (int)code : 4; }
        finally { CloseHandle(pi.process); }
    }

    const string Html = @"<!doctype html><meta charset='utf-8'><title>ND isolated draft</title>
<style>div, section { margin: 2px; padding: 4px; width: 460px; min-height: 38px; }
section { display: flex } button { margin: 8px } p { margin: 0 }
[contenteditable]:empty::before, p.empty::before { content: attr(data-placeholder); pointer-events: none; color: gray }
p.empty::before { float: left; height: 0 }
#overlay {position:relative} #overlay span {position:absolute;left:14px;top:12px;pointer-events:none}
article { margin:4px; width:130px; padding:3px;position:relative } article span { display:block;cursor:pointer }
aside { display:none;position:absolute;left:100%;bottom:0;width:130px;background:#ddd; padding:4px } aside b { display:block;padding:6px }
</style>
<section><div contenteditable><p class='empty' data-placeholder='请输入'><br></p></div><button>回复</button></section>
<section><div contenteditable data-placeholder='请输入'>请输入</div><button>回复</button></section>
<section><div contenteditable data-placeholder='请输入' id='steal'></div><button>回复</button></section>
<section><div contenteditable data-placeholder='请输入' id='select'></div><button>回复</button></section>
<section id='overlay'><div contenteditable id='ndSeparate'></div><span>独立占位</span></section>
<article>行 A<span>更多操作</span></article>
<article>行 B<span>更多操作</span><aside role='menu'><b role='menuitem'>测试菜单 A</b><b role='menuitem'>测试菜单 B</b></aside></article>
<script>
let input = 0, click = 0, enter = 0, selected = '';
document.querySelector('article:last-of-type span').addEventListener('mouseover', e => e.target.nextElementSibling.style.display = 'block');
document.querySelector('aside').addEventListener('click', e => selected = e.target.textContent);
document.addEventListener('input', e => {
    input++;
    const p = e.target.querySelector('p');
    if (p) p.classList.remove('empty');
    if (e.target.id === 'steal') document.querySelector('div').focus();
    if (e.target.id === 'select') getSelection().selectAllChildren(e.target);
});
document.addEventListener('click', () => click++);
document.addEventListener('keydown', e => { if (e.key === 'Enter') enter++ });
</script>";

    static readonly JavaScriptSerializer json = new JavaScriptSerializer();

    static Step Locate(Rows page, string op, string name, int index)
    {
        dynamic data = json.DeserializeObject(json.Serialize(page.Page(new Step { text = name })));
        if (index >= data["rows"].Length) throw new Exception("Missing fixture label: " + name);
        var row = data["rows"][index];
        var matches = ((object[])row["cells"]).Cast<dynamic>().Where(c => c["name"] == name).ToArray();
        if (matches.Length != 1) throw new Exception("Ambiguous fixture label: " + name);
        return new Step { op = op, row = row["row"], key = matches[0]["key"], name = name };
    }

    static void CheckDiagnostics(UI doc, int pid, Func<string, string> dom)
    {
        var live = Rows.Capture(doc, pid, "fixture", true);
        var initial = dom("document.activeElement.tagName");
        Action<string, int, string> check = (label, index, expected) => {
            var step = Locate(live, "editorInfo", label, index);
            Desktop.ValidateDraft(step);
            var anchor = live.Resolve(step);
            var response = json.Serialize(Desktop.EditorInfo(doc, pid, anchor));
            dynamic result = json.DeserializeObject(response);
            if (!result["readOnly"] || response.Contains(label) || response.Contains("ndSeparate") ||
                response.Contains("回复") || result["reason"] != expected)
                throw new Exception("Unexpected diagnostic: " + response);
            if (expected == "separate_editor")
            {
                try { Desktop.DraftEditor(doc, pid, anchor); }
                catch (InvalidOperationException) { return; }
                throw new Exception("Unverified neighbor selected");
            }
        };
        check("请输入", 0, "chromium_candidate");
        check("请输入", 1, "not_generated_placeholder");
        check("独立占位", 0, "separate_editor");
        var query = new Step { op="editorInfo", name="请输入" };
        if (Desktop.InspectPoint(doc, pid, live, query, c => c.Element).reason != "ambiguous_label")
            throw new Exception("Chose an ambiguous label");
        query = Locate(live, "editorInfo", "请输入", 0);
        var anchorCell = live.Resolve(query);
        var editor = Desktop.DraftEditor(doc, pid, anchorCell);
        var other = Desktop.DraftEditor(doc, pid, live.Resolve(Locate(live, "editorInfo", "请输入", 1)));
        var parentHit = Desktop.InspectPoint(doc, pid, live, query, c => editor);
        if (!parentHit.pointMatched || parentHit.reason != "chromium_candidate" || parentHit.binding != "enclosing_editor")
            throw new Exception("Editor hit not bound " + json.Serialize(parentHit));
        var paragraph = TreeWalker.ControlViewWalker.GetParent(anchorCell.Element);
        var paragraphHit = Desktop.InspectPoint(doc, pid, live, query, c => paragraph);
        if (!paragraphHit.pointMatched || paragraphHit.reason != "chromium_candidate")
            throw new Exception("Paragraph hit not bound " + json.Serialize(paragraphHit));
        int calls = 0;
        var simple = Locate(live,"editorInfo","请输入",2);
        var simpleEditor = Desktop.DraftEditor(doc,pid,live.Resolve(simple));
        foreach (bool textFirst in new[] { true,false })
        {
            calls = 0;
            var alternate = Desktop.InspectPoint(doc,pid,live,simple,c=> (++calls == 1) == textFirst ? c.Element : simpleEditor);
            if (calls != 2 || !alternate.pointMatched || alternate.binding != "enclosing_editor" ||
                alternate.reason != "chromium_candidate" || alternate.needsFreshRows)
                throw new Exception("Text/Group mismatch " + json.Serialize(alternate));
        }
        calls = 0;
        var moved = Desktop.InspectPoint(doc, pid, live, query, c => ++calls == 1 ? editor : other);
        var covered = Desktop.InspectPoint(doc, pid, live, query, c => other);
        var obscured = Desktop.InspectPoint(doc, pid, live, query, c => {
            throw new Vision.PointException("other_top_process", "before_uia");
        });
        if (obscured.reason != "other_top_process" || obscured.stage != "before_uia" ||
            obscured.rendererComparison != "not_checked" || obscured.pointMatched || obscured.row != null ||
            json.Serialize(obscured).Contains(query.name)) throw new Exception("Lost point classification");
        if (moved.reason != "point_changed" || !moved.needsFreshRows || moved.pointMatched || moved.row != null || covered.pointMatched ||
            covered.reason != "ia2_point_mismatch" || covered.row != null || json.Serialize(covered).Contains(query.name))
            throw new Exception("Stale or foreign hit accepted");
        if (dom("document.activeElement.tagName") != initial || dom("[input, click, enter]") != "[0,0,0]")
            throw new Exception("Diagnostic interacted with document");
        Console.WriteLine("PASS read-only editorInfo, Text/Group both orders, paragraph ({0}), stale, sibling, no focus change", paragraphHit.binding);
    }

    [DllImport("user32.dll")] static extern IntPtr WindowFromPoint(Point point);
    [DllImport("user32.dll")] static extern IntPtr GetAncestor(IntPtr h, uint flags);

    static Accessibility.IAccessible TestHit(IntPtr handle, Rows.Cell cell, Point? at = null)
    {
        var p = at ?? Desktop.Center(cell);
        if (GetAncestor(WindowFromPoint(p), 2) != handle) throw new Exception("Outside private fixture");
        var node = Desktop.ScreenObject(p);
        if (node == null) throw new Exception("No private desktop OS hit");
        return node;
    }

    // Real HWNDs and GUI thread focus, with synthetic Chromium class names in
    // this fixture process only. No characters are sent in this topology test.
    [StructLayout(LayoutKind.Sequential, CharSet=CharSet.Unicode)] struct FixtureClass
    {
        public uint style;
        public IntPtr proc;
        public int clsExtra, winExtra;
        public IntPtr instance, icon, cursor, brush;
        public string menu, name;
    }
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode)] static extern IntPtr GetModuleHandle(string module);
    [DllImport("kernel32.dll", CharSet=CharSet.Ansi, ExactSpelling=true)] static extern IntPtr GetProcAddress(IntPtr module, string name);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern ushort RegisterClass(ref FixtureClass wc);
    [DllImport("user32.dll", CharSet=CharSet.Unicode,SetLastError=true)] static extern IntPtr CreateWindowEx(int ex,string name,string title,int style,
        int x,int y,int width,int height,IntPtr parent,IntPtr menu,IntPtr instance,IntPtr param);
    [DllImport("user32.dll")] static extern IntPtr SetFocus(IntPtr h);
    [DllImport("user32.dll")] static extern bool DestroyWindow(IntPtr h);
    [DllImport("user32.dll")] static extern bool ShowWindow(IntPtr h, int command);
    [DllImport("user32.dll")] static extern bool SetLayeredWindowAttributes(IntPtr h, uint key, byte alpha, uint flags);

    static IntPtr LayeredFixture()
    {
        var popup = CreateWindowEx(0x8080080,"STATIC","",unchecked((int)0x90000006),40,40,60,25,
            IntPtr.Zero,IntPtr.Zero,GetModuleHandle(null),IntPtr.Zero);
        if (popup == IntPtr.Zero || !SetLayeredWindowAttributes(popup,0,120,2) || Desktop.CropStyle(popup) != "layered_alpha" ||
            !SetLayeredWindowAttributes(popup,0,255,3) || Desktop.CropStyle(popup) != "layered_color_key" ||
            !SetLayeredWindowAttributes(popup,0,255,2) || Desktop.CropStyle(popup) != "layered_opaque")
            throw new Exception("Layered style mismatch");
        if (CreateWindowEx(0,"STATIC","",0x50000004,8,6,7,9,popup,IntPtr.Zero,GetModuleHandle(null),IntPtr.Zero) == IntPtr.Zero)
            throw new Exception("Missing crop offset marker");
        return popup;
    }

    internal static void CheckCrossProcessLayer(IntPtr popup)
    {
        if (popup == IntPtr.Zero || Desktop.CropStyle(popup) != "layered_opaque") throw new Exception("No test layer");
        var frame = Vision.Geometry(popup);
        // A solid fixture alone cannot detect a provider ignoring the source offset.
        var area = new Rectangle(frame.client[0]+4,frame.client[1]+3,48,18);
        var parts = Vision.Uncovered(area,new[] { new Rectangle(area.X+16,area.Y,12,18) });
        using (var first = new SoftwareBitmap(BitmapPixelFormat.Bgra8,48,18,BitmapAlphaMode.Ignore))
        using (var next = new SoftwareBitmap(BitmapPixelFormat.Bgra8,48,18,BitmapAlphaMode.Ignore))
        {
            Vision.DrawLayerParts(first,popup,frame,area,parts,false);
            Vision.DrawLayerParts(next,popup,frame,area,parts,true);
            Vision.ComparePixels(first,next,new Rectangle(Point.Empty,area.Size));
            using (var stream = new MemoryStream(Convert.FromBase64String(Vision.CropPng(first))))
            using (var result = new Bitmap(stream))
            {
                for (int x = 0; x < area.Width; x++) for (int y = 0; y < area.Height; y++)
                    if (result.GetPixel(x,y).ToArgb() != (x >= 16 && x < 28 ? Color.Black : x >= 4 && x < 11 && y >= 3 && y < 12 ?
                        SystemColors.ControlDarkDark : Color.White).ToArgb()) throw new Exception("Layered crop pixel mismatch " + x + "," + y);
            }
            Vision.Paint(next,g => g.FillRectangle(Brushes.Red,1,1,1,1));
            try { Vision.ComparePixels(first,next,new Rectangle(Point.Empty,area.Size)); throw new Exception("Changed frame accepted"); }
            catch (InvalidOperationException) { }
        }
        Console.WriteLine("PASS cross-process target-only layered crop, offset marker, masked PNG pixels, changed frame, alpha, color key");
    }

    [DllImport("user32.dll",CharSet=CharSet.Unicode)] static extern IntPtr FindWindow(string name,string title);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h,out int pid);
    [DllImport("user32.dll")] static extern bool SetWindowPos(IntPtr h,IntPtr after,int x,int y,int w,int height,uint flags);

    // Emulate Chromium's compositor *topology* across real processes on the
    // private desktop. This does not ask the host GPU for any desktop pixels.
    static int SurfaceChild(string name)
    {
        var root = FindWindow("Chrome_WidgetWin_1",name);
        int pid;
        if (root == IntPtr.Zero || GetWindowThreadProcessId(root,out pid) == 0 ||
            !Desktop.CropProcessInfo(new Desktop.Target { Handle=root, Owner=pid, Started=Desktop.RequireOwnerStart(pid) },
                Process.GetCurrentProcess().Id).DirectChild) return 4;
        var instance = GetModuleHandle(null);
        var wc = new FixtureClass { name="Intermediate D3D Window", instance=instance,
            proc=GetProcAddress(GetModuleHandle("user32.dll"),"DefWindowProcW") };
        if (RegisterClass(ref wc) == 0) return 5;
        var surface = CreateWindowEx(0x280024,wc.name,"",0x5c000000,0,0,180,90,root,IntPtr.Zero,instance,IntPtr.Zero);
        if (surface == IntPtr.Zero) return 1000 + Marshal.GetLastWin32Error();
        if (!SetWindowPos(surface,new IntPtr(1),0,0,180,90,16)) return 6;
        using (var ready = EventWaitHandle.OpenExisting(name+"-ready"))
        using (var finish = EventWaitHandle.OpenExisting(name+"-finish"))
        {
            ready.Set();
            var loop = new ApplicationContext();
            var thread = GetCurrentThreadId();
            var watch = ThreadPool.RegisterWaitForSingleObject(finish,(_,expired)=>PostThreadMessage(thread,18,IntPtr.Zero,IntPtr.Zero),null,6000,true);
            Application.Run(loop);
            watch.Unregister(null);
            DestroyWindow(surface);
        }
        return 0;
    }

    [DllImport("user32.dll")] static extern bool PostThreadMessage(uint thread,int msg,IntPtr wp,IntPtr lp);
    static void CheckSurface(Form form,string desktop)
    {
        var instance = GetModuleHandle(null);
        var root = (IntPtr)form.Invoke(new Func<IntPtr>(() => CreateWindowEx(0x8000088,"Chrome_WidgetWin_1",desktop,
            unchecked((int)0x80000000),60,60,180,90,IntPtr.Zero,IntPtr.Zero,instance,IntPtr.Zero)));
        if (root == IntPtr.Zero) throw new Exception("Missing surface host");
        var done = new TaskCompletionSource<int>();
        using (var ready = new EventWaitHandle(false,EventResetMode.ManualReset,desktop+"-ready"))
        using (var finish = new EventWaitHandle(false,EventResetMode.ManualReset,desktop+"-finish"))
        {
            try
            {
                form.Invoke(new Action(()=>{
                    ShowWindow(root,8);
                    if (CreateWindowEx(0x20,"Chrome_RenderWidgetHostHWND","",0x50000000,0,0,180,90,root,IntPtr.Zero,instance,IntPtr.Zero) == IntPtr.Zero)
                        throw new Exception("Missing surface renderer");
                }));
                StartChild(desktop,desktop,done,"--surface");
                if (!ready.WaitOne(3500)) throw new Exception("Surface not ready " + (done.Task.IsCompleted ? done.Task.Result : -1));
                int pid = Process.GetCurrentProcess().Id;
                var target = new Desktop.Target { Handle=root,Owner=pid,Started=Desktop.RequireOwnerStart(pid) };
                var area = new Rectangle(70,70,86,35);
                var info = Desktop.CropChildInfo(target,area);
                if (!Desktop.CropChild(target,area) || !info.SameSurface(Desktop.CropChildInfo(target,area)))
                    throw new Exception("Unverified compositor " + json.Serialize(info));
                try { Vision.CropMasks(UI.FromHandle(root),pid,area); throw new Exception("Unbound foreign child accepted"); }
                catch (InvalidOperationException ex) { if (ex.Message != "Crop contains another process.") throw; }
                // The child-ready event predates the first composed frame on a
                // powered-down display. Keep the actual two-frame check strict.
                Task.Delay(300).Wait();
                var png = json.Serialize(Vision.ReadCrop(target,area,Vision.Geometry(root),()=>{
                    if (!info.SameSurface(Desktop.CropChildInfo(target,area))) throw new Exception("Surface changed");
                },new[] {area},true,info,verifyFrame:true));
                if (!png.Contains("pngBase64")) throw new Exception("No target-only PNG");
                var frame = Vision.Geometry(root);
                var scope = Desktop.PreviewArea(target,Desktop.CropBounds(null,frame,true));
                dynamic absent = json.DeserializeObject(json.Serialize(Rows.ReadView(target,
                    new Step { op="observeRows", expect="Heading", text="Item" },()=>{},false)));
                if (absent["verified"] || absent["rows"].Length!=0 || absent["reason"]!="renderer_provider_mismatch" ||
                    absent["providerIssue"]==null) throw new Exception("Missing provider diagnostic "+absent["reason"]);
                Console.WriteLine("PASS renderer without UIA document, providerIssue="+absent["providerIssue"]);
                var previewSurface = Desktop.CropChildInfo(target,scope);
                var preview = json.Serialize(Vision.ReadCrop(target,scope,frame,()=>{
                    if (!previewSurface.SameSurface(Desktop.CropChildInfo(target,scope))) throw new Exception("Surface changed");
                },new[] {scope},true,previewSurface,true,true));
                if (scope != new Rectangle(60,60,180,90) || !preview.Contains("pngBase64")) throw new Exception("Preview surface rejected");
                try { Vision.ReadCrop(target,scope,frame,()=>{},new[] {scope},false,preview:true); throw new Exception("Screen fallback accepted"); }
                catch (Vision.PointException ex) { if (ex.Reason != "target_only_required") throw; }
                form.Invoke(new Action(()=>ShowWindow(info.Renderer,0)));
                var blocked = Desktop.CropChildInfo(target,area);
                if (!blocked.uniqueForeign || !blocked.hidden || blocked.hiddenRenderers != 1 ||
                    blocked.rendererHit || blocked.d3dCandidate) throw new Exception("Hidden D3D binding accepted");
                try { Desktop.PreviewArea(target,scope); throw new Exception("Hidden renderer accepted"); }
                catch (Vision.PointException ex) { if (ex.Reason != "renderer_hidden") throw; }
                form.Invoke(new Action(()=>ShowWindow(info.Renderer,8)));
                if (Desktop.PreviewArea(target,scope) != scope) throw new Exception("Missing restored renderer");
                Console.WriteLine("PASS compositor preview, hidden refusal, restored, no screen fallback");
                var probe = Desktop.CropChildInfo(target,area);
                if (info.Style != 0x5c000000) throw new Exception("Unexpected clipped surface style");
                probe.Style = 0x58000000;
                if (info.SameSurface(probe)) throw new Exception("Changed compositor style accepted");
                probe.Style = info.Style;
                probe.Thread++;
                if (info.SameSurface(probe)) throw new Exception("Replaced compositor accepted");
                form.Invoke(new Action(()=>SetWindowPos(root,IntPtr.Zero,60,60,190,90,20)));
                if (info.SameSurface(Desktop.CropChildInfo(target,area)) || Desktop.CropChildInfo(target,area).d3dCandidate)
                    throw new Exception("Partial compositor accepted");
                Console.WriteLine("PASS synthetic cross-process D3D target PNG, unbound/resize/thread change rejected");
            }
            finally
            {
                finish.Set();
                done.Task.Wait(3000);
                form.Invoke(new Action(()=>DestroyWindow(root)));
            }
            if (!done.Task.IsCompleted || done.Task.Result != 0) throw new Exception("Surface test failed to exit");
        }
    }

    static void CheckNativeFocus(Form form)
    {
        var instance = GetModuleHandle(null);
        var proc = GetProcAddress(GetModuleHandle("user32.dll"), "DefWindowProcW");
        foreach (var name in new[] { "Chrome_WidgetWin_1", "Chrome_RenderWidgetHostHWND" })
        {
            var wc = new FixtureClass { name = name, instance = instance, proc = proc, brush = new IntPtr(6) };
            if (proc == IntPtr.Zero || RegisterClass(ref wc) == 0) throw new Exception("Private test classes unavailable");
        }
        Func<IntPtr,string,IntPtr> child = (parent, cls) => {
            var h = CreateWindowEx(0, cls, "", 0x50000000, 0, 0, 50, 50, parent, IntPtr.Zero, instance, IntPtr.Zero);
            if (h == IntPtr.Zero) throw new Exception("Private test window unavailable");
            return h;
        };
        var root = form.Handle;
        var widget = child(root,"Chrome_WidgetWin_1");
        try
        {
            int pid = Process.GetCurrentProcess().Id;
            var renderer = child(widget,"Chrome_RenderWidgetHostHWND");
            var sibling = child(widget,"Chrome_RenderWidgetHostHWND");
            var text = child(widget,"Edit");
            if (Desktop.NativeWindowFailure(root,pid,renderer) != null ||
                Desktop.NativeWindowFailure(root,pid,widget) != "native_widget_proxy" ||
                Desktop.NativeWindowFailure(root,pid,text) != "native_not_renderer" ||
                Desktop.NativeWindowFailure(widget,pid,renderer) != "native_other_root" ||
                Desktop.NativeWindowFailure(root,pid+1,renderer) != "native_other_process" ||
                Desktop.NativeStateFailure(0x20010000) != "native_protected" ||
                Desktop.NativeStateFailure(1) != "native_unavailable" || Desktop.NativeStateFailure(0x8000) != "native_invisible" ||
                Desktop.NativeStateFailure(0x10000) != "native_offscreen" || Desktop.NativeStateFailure(4) != null)
                throw new Exception("Wrong native mismatch classification");
            Console.WriteLine("PASS native renderer, widget, process, root and protected state classification");
            var owner = new Desktop.Target { Handle = root, Owner = pid, Started = Desktop.RequireOwnerStart(pid) };
            var frame = Vision.Geometry(root);
            var part = new Rectangle(frame.client[0]+30, frame.client[1]+30, 40, 30);
            string evidence = json.Serialize(Desktop.CropChildInfo(owner, part));
            dynamic details = json.DeserializeObject(evidence);
            int renderers = 0;
            foreach (dynamic item in details["intersections"])
            {
                if (!item["renderer"]) continue;
                ++renderers;
                if (item["chain"] != "nested" || !item["process"]["sameProcess"] || !item["process"]["sameImage"] ||
                    item["rect"][0] != part.X || item["rect"][1] != part.Y || item["rect"][2] != 20 || item["rect"][3] != 20)
                    throw new Exception("Child clipping or ancestry mismatch");
            }
            if (renderers != 2 || details["incomplete"] || details["foreignHit"] || evidence.Contains("Chrome_") ||
                evidence.Contains(".exe") || evidence.Contains("\"pid\"") || evidence.Contains("\"handle\""))
                throw new Exception("Unexpected child diagnostic disclosure");
            var outside = new Rectangle(frame.client[0]+100, frame.client[1]+100, 40, 30);
            if (json.Serialize(Desktop.CropChildInfo(owner,outside)).Contains("\"renderer\":true"))
                throw new Exception("Off-region child reported");
            Console.WriteLine("PASS cropInfo nested children, clipped rectangles and private identities");
            Action<IntPtr,string,bool> check = (target, relation, accept) => {
                SetFocus(target);
                var info = new Desktop.NativeFocusInfo();
                var result = Desktop.WebFocus(root, pid, renderer, null, info);
                if (info.relation != relation || info.accepted != accept || result != (accept ? target : IntPtr.Zero) ||
                    (!accept && info.reason != "native_focus_" + relation)) throw new Exception("Focus topology " + json.Serialize(info));
            };
            check(widget,"widget",true);
            check(renderer,"renderer",true);
            ShowWindow(renderer,0);
            var hidden = new Desktop.NativeFocusInfo();
            if (Desktop.WebFocus(root,pid,renderer,null,hidden) != IntPtr.Zero || hidden.reason != "renderer_hidden")
                throw new Exception("Hidden renderer accepted");
            ShowWindow(renderer,8);
            check(renderer,"renderer",true);
            var changed = new Desktop.NativeFocusInfo();
            Desktop.WebFocus(root, pid, renderer, null, changed, widget);
            if (changed.reason != "native_focus_changed") throw new Exception("Receiver change accepted");
            check(sibling,"other_renderer",false);
            check(text,"widget_child",false);
            check(IntPtr.Zero,"none",false);
            Console.WriteLine("PASS Win32 focus widget/renderer, sibling, edit, missing and changed receiver rejected");
        }
        finally { DestroyWindow(widget); }
    }

    static void CheckRecovery(Action attempt, Desktop.DraftProgress progress, string expectedError, string phase, bool? expanded)
    {
        try { attempt(); }
        catch (InvalidOperationException failure)
        {
            string wire = Session.EncodeReply(new Reply { Draft=progress, error=failure.Message });
            dynamic reply = json.DeserializeObject(wire);
            if (json.Deserialize<Reply>(wire).ok || ((object[])reply["results"]).Length != 0 ||
                reply["error"] != failure.Message || !failure.Message.Contains(expectedError) ||
                wire.Contains("请输入") || wire.Contains("写一段话") || wire.Contains("不会继续"))
                throw new Exception("Invalid draft error reply",failure);
            if (phase == null)
            {
                if (!progress.Sent || wire.Contains("draftRecovery")) throw new Exception("Partial write reported as unwritten");
                return;
            }
            var recovery = reply["draftRecovery"];
            if (recovery.Count != 5 || recovery["phase"] != phase || !Object.Equals(recovery["expanded"],expanded) ||
                !recovery["needsFreshRows"] || recovery["written"] || recovery["submitted"] ||
                Session.EncodeReply(new Reply { ok=true, Draft=progress }).Contains("draftRecovery"))
                throw new Exception("Invalid draft recovery fields");
            return;
        }
        throw new Exception("Draft failure expected");
    }

    static void CheckAccessible(IntPtr handle, UI doc, int pid, Func<string, string> dom)
    {
        dom(@"document.body.innerHTML=`<section><div contenteditable><p class='empty' data-placeholder='写一段话'><br></p></div></section>
            <section><div contenteditable>写一段话</div></section>
            <section><div contenteditable data-placeholder='写一段话' id='steal'></div></section>
            <section><div contenteditable data-placeholder='写一段话' id='select'></div></section>`; input=click=enter=0");
        Task.Delay(300).Wait();
        Desktop.DraftProgress progress = null;
        string fault = null;
        Func<int,string,object> run = (index,text) => {
            var live = Rows.Capture(doc, pid, "fixture", true);
            var at = Locate(live, "draft", "写一段话", index);
            var cell = live.Resolve(at);
            var enclosing = Desktop.DraftEditor(doc, pid, cell);
            UI bound;
            var part = Desktop.BindPoint(pid, cell, enclosing, true, new Desktop.Diagnostic(), out bound);
            if (part == null || bound == null) throw new Exception("Enclosing field was not bound");
            var native = TestHit(handle, cell);
            var proxy = new Desktop.Diagnostic();
            var resolved = Desktop.ProxyPoint(handle, pid, cell, enclosing, true, proxy, native);
            var candidate = Desktop.AccessibleEditor.Probe(handle, pid, cell, part, bound);
            if (candidate.Info.contains != 2 || !candidate.Info.anchorMatched || !candidate.Info.pointMatched ||
                !candidate.SameHit(cell, pid) || Desktop.AccessibleEditor.Probe(handle, pid, cell).Ready)
                throw new Exception("Ambiguous renderer test " + json.Serialize(candidate.Info));
            if (index == 1 && text == "stop" && dom("input") == "0")
            {
                if (candidate.Ready || resolved != null || proxy.NativeEditor != null) throw new Exception("Accepted actual text");
                return null;
            }
            if (!candidate.Ready || resolved == null || !proxy.nativeMatched || !proxy.sameRenderer ||
                !candidate.SameEditor(proxy.NativeEditor)) throw new Exception("Proxy binding " + json.Serialize(proxy));
            if (index == 0)
            {
                var other = live.Resolve(Locate(live, "editorInfo", "写一段话", 1));
                if (Desktop.ProxyPoint(handle,pid,cell,enclosing,true,new Desktop.Diagnostic(),TestHit(handle,other)) != null)
                    throw new Exception("Accepted a different native point");
            }
            return proxy.NativeEditor.Write(handle, pid, text, () => {}, () => {
                if (fault == "before_focus") throw new Vision.PointException("label_mismatch","native_point");
                var again = new Desktop.Diagnostic();
                if (Desktop.ProxyPoint(handle,pid,live.Resolve(at),enclosing,true,again,TestHit(handle,cell)) == null ||
                    !proxy.SameBinding(again)) throw new Exception("Unstable native point");
            }, dy => live.CheckDraftPeers(at, cell, dy), (moved, stage) => {
                if (fault != null) throw new Vision.PointException(fault,"native_point");
                var after = new Desktop.Diagnostic();
                Desktop.ProxyPoint(handle,pid,moved,enclosing,true,after,TestHit(handle,moved));
                return after.NativeEditor;
            }, progress);
        };
        run(1, "stop");
        var timer = Stopwatch.StartNew();
        const string sample = "你好，Text 3.14！中英";
        dynamic receipt = json.DeserializeObject(json.Serialize(run(0, sample)));
        if (receipt["value"] != sample || !receipt["verified"] || receipt["submitted"]) throw new Exception("Bad IA2 receipt");
        long ms = timer.ElapsedMilliseconds;
        for (int i = 0; i < 2; i++)
        {
            try { run(1, "不再输入"); throw new Exception("Lost focus or selection ignored"); }
            catch (InvalidOperationException) { }
        }
        if (dom("Array.from(document.querySelectorAll('div')).map(e => e.textContent)") != json.Serialize(new[] { sample, "写一段话", "不", "不" }) ||
            dom("[input, click, enter]") != json.Serialize(new[] { sample.Length + 2, 0, 0 })) throw new Exception("Unexpected IA2 DOM " + dom("[input,click,enter]"));
        Console.WriteLine("PASS IA2 draft in {0} ms, OS point + overlapping renderers, real text protected, focus, selection, no submission", ms);
        dom(@"document.body.innerHTML=`<style>section{position:fixed;bottom:10px;left:4px;align-items:flex-start}
            section div {height:44px;width:260px} section div:focus {height:104px} section span {margin:6px}</style>
            <section><div contenteditable data-placeholder='写一段话'></div><span>Send</span></section>
            <section style='bottom:200px'><div contenteditable>写一段话</div></section>`;input=click=enter=0");
        Task.Delay(250).Wait();
        fault = "before_focus";
        progress = new Desktop.DraftProgress();
        CheckRecovery(()=>run(1,"不会继续"),progress,"native_point, reason=label_mismatch","before_focus",null);
        foreach (string reason in new[] { "uia_type_mismatch", "label_mismatch" })
        {
            fault = reason;
            progress = new Desktop.DraftProgress();
            CheckRecovery(()=>run(1,reason == "uia_type_mismatch" ? null : "不会继续"),progress,
                "native_point, reason=" + reason,"after_focus",true);
            if (dom("[input,click,enter,document.activeElement.textContent]") != "[0,0,0,\"\"]")
                throw new Exception("Unexpected IA2 input on rejected binding");
            dom("document.activeElement.blur()");
            Task.Delay(200).Wait();
        }
        fault = null;
        progress = null;
        Console.WriteLine("PASS IA2 draftRecovery before focus, focus-only and draft after expansion, zero input");
        dynamic focused = json.DeserializeObject(json.Serialize(run(1, null)));
        if (!focused["verified"] || !focused["focused"] || !focused["expanded"] || focused["alreadyFocused"] || focused["written"] ||
            dom("[input,click,enter]") != "[0,0,0]") throw new Exception("Unexpected focus-only result " + json.Serialize(focused));
        dynamic ready = json.DeserializeObject(json.Serialize(run(1,null)));
        if (!ready["alreadyFocused"] || ready["expanded"] || ready["nativeFocus"] != "widget" || dom("[input,click,enter]") != "[0,0,0]") throw new Exception("Repeated focus");
        dom("document.activeElement.blur()");
        Task.Delay(200).Wait();
        dynamic expanded = json.DeserializeObject(json.Serialize(run(1,"测试！")));
        if (!expanded["verified"] || expanded["value"] != "测试！" || dom("[input,click,enter]") != "[3,0,0]")
            throw new Exception("Expanded field write failed");
        Console.WriteLine("PASS expand on focus, focus only, already focused, same editor write, no submit");
        dom(@"document.body.innerHTML='<p>Group A</p><p>Group B</p>';window.scrollTo(0,0)");
        Task.Delay(240).Wait();
        var labels = Rows.Capture(doc, pid, "fixture", true);
        var a = labels.Resolve(Locate(labels, "hitInfo", "Group A", 0));
        var b = labels.Resolve(Locate(labels, "hitInfo", "Group B", 0));
        var diagnostic = new Desktop.Diagnostic();
        if (Desktop.ProxyPoint(handle,pid,a,a.Element,false,diagnostic,TestHit(handle,a)) == null ||
            diagnostic.binding != "ia2_label" || !diagnostic.pointMatched || !diagnostic.sameName || !diagnostic.sameRect ||
            Desktop.ProxyPoint(handle,pid,a,a.Element,false,new Desktop.Diagnostic(),TestHit(handle,b)) != null ||
            Desktop.ProxyPoint(handle,pid,a,b.Element,false,new Desktop.Diagnostic(),TestHit(handle,a)) != null)
            throw new Exception("Invalid native label binding " + json.Serialize(diagnostic));
        var mismatch = new Desktop.Diagnostic();
        var wrong = new Rows.Cell { Type="Text", Name="different", Bounds=a.Bounds, Original=a.Original, Runtime=a.Runtime, Element=a.Element };
        if (Desktop.ProxyPoint(handle,pid,wrong,a.Element,false,mismatch,TestHit(handle,a)) != null ||
            mismatch.reason != "label_mismatch" || mismatch.rendererComparison == "not_checked" || mismatch.pointMatched)
            throw new Exception("Label mismatch has no renderer diagnosis");
        Console.WriteLine("PASS native label, renderer diagnosis, wrong native or UIA target rejected");
    }

    static void CheckWebContinue(IntPtr handle, UI doc, int pid, Func<string,string> dom)
    {
        var target = new Desktop.Target { Handle=handle,Owner=pid,Started=Desktop.RequireOwnerStart(pid) };
        var frame = Vision.Geometry(handle);
        var full = String.Concat(Enumerable.Repeat("测试中文，Text 3.14！AB 中文。",14)).Substring(0,212);
        string prefix = full.Substring(0,84);
        dom("document.body.innerHTML='<main role=dialog style=\"position:fixed;left:10px;bottom:100px;display:flex;align-items:flex-start\"><div contenteditable style=\"font:13px/18px Arial;width:515px;min-height:36px;overflow-wrap:anywhere\"><p>"+prefix+"</p></div><span style=\"margin-top:14px\">Post</span></main>';var nd=document.querySelector('div'),draftRun=nd.firstChild.firstChild;nd.focus();getSelection().collapse(draftRun,84);input=click=enter=0");
        Task.Delay(240).Wait();
        Func<bool,Rows> capture = view => view ? Rows.CaptureView(target,true) : Rows.Capture(doc,pid,target.Token,true);
        bool scoped = false;
        var live = capture(scoped);
        var selector = Locate(live,"draftPrefix",prefix,0);
        var cell = live.Resolve(selector);
        var editor = Desktop.DraftEditor(doc,pid,cell);
        if (cell.Original.Height < 30 || TreeWalker.ControlViewWalker.GetParent(editor).Current.ControlType != ControlType.Window)
            throw new Exception("Missing wrapped text in Chromium dialog");
        var query = new Step { row=selector.row,key=selector.key,expect=prefix };
        Rows receipt = null;
        int checks = 0;
        // The private desktop has no global UIA focus. Use only the fixture's
        // own provider focus. Native GUI thread and renderer checks stay live.
        Func<bool,object> call = read => {
            query.op = read ? "draftPrefix" : "continueDraft";
            query.text = read ? null : full;
            if (read) query.snapshot = null;
            Desktop.ValidatePrefix(query);
            var prior = read ? null : (Desktop.WebPrefix)receipt.TakePrefix(target.Token,query,7);
            var page = capture(scoped);
            var anchor = page.Resolve(selector);
            return Desktop.ResumeWebDraft(target,page,selector,anchor,query,receipt,prior,7,frame,scoped ? "renderer" : "window",
                p=>{ ++checks; page.CheckView(target); if (Vision.PointOwner(handle,p) != null) throw new InvalidOperationException("covered"); },
                ()=>editor.Current.HasKeyboardFocus ? editor : null,out receipt);
        };
        Action verify = () => {
            var wire = json.Serialize(call(true));
            dynamic result = json.DeserializeObject(wire);
            if (!result["verified"] || !result["caretAtEnd"] || !result["readOnly"] || result["matchedUtf16"] != prefix.Length ||
                result["via"] != "Chromium" || wire.Contains(prefix) || dom("[input,click,enter]") != "[0,0,0]")
                throw new Exception("Unexpected Chromium prefix result");
            query.snapshot = result["snapshot"];
        };
        Action<Action> reject = tryCall => {
            try { tryCall(); } catch(InvalidOperationException) { return; }
            throw new Exception("Unsafe Chromium continuation accepted");
        };
        // Negative controls must fail before any character can leave the tool.
        query.expect = prefix.Substring(0,83);
        reject(()=>call(true));
        query.expect = prefix;
        verify();
        query.expect = prefix + "!";
        reject(()=>receipt.TakePrefix(target.Token,query,7));
        query.expect = prefix;
        verify();
        reject(()=>receipt.TakePrefix(target.Token,query,8));
        reject(()=>receipt.TakePrefix(target.Token,query,7));
        dom("getSelection().collapse(draftRun,1)"); Task.Delay(150).Wait();reject(()=>call(true));
        dom("getSelection().selectAllChildren(nd)"); Task.Delay(150).Wait();reject(()=>call(true));
        dom("nd.blur()"); Task.Delay(150).Wait();reject(()=>call(true));
        dom("nd.focus();getSelection().collapse(draftRun,84)");Task.Delay(160).Wait();
        verify();
        dom("getSelection().collapse(draftRun,1)"); Task.Delay(130).Wait();reject(()=>call(false));
        dom("getSelection().collapse(draftRun,84)");Task.Delay(160).Wait();
        verify();
        var mask = CoverLabel(handle,cell,Desktop.Center(cell).X-3,7);
        try { reject(()=>call(false)); } finally { CloseCover(handle,mask); }
        verify();
        dom("var replacement=nd.cloneNode(true);nd.replaceWith(replacement);nd=replacement;draftRun=nd.firstChild.firstChild;nd.focus();getSelection().collapse(draftRun,84)");
        Task.Delay(200).Wait();
        reject(()=>call(false));
        live=capture(scoped);
        selector=Locate(live,"draftPrefix",prefix,0);
        query.row=selector.row;query.key=selector.key;
        cell=live.Resolve(selector);
        editor=Desktop.DraftEditor(doc,pid,cell);
        verify();
        dom("window.prevented=0;window.blockEditEvent=e=>{++prevented;e.preventDefault()};nd.addEventListener('beforeinput',blockEditEvent)");
        var spent = receipt;
        try { call(false); throw new Exception("Blocked suffix acknowledged"); }
        catch (InvalidOperationException ex)
        {
            if (!ex.Message.Contains("readback_timeout, lastVerifiedUtf16=84") || ex.Message.Contains(prefix)) throw;
        }
        reject(()=>spent.TakePrefix(target.Token,query,7));
        if (dom("[prevented,input,click,enter]") != "[1,0,0,0]" || dom("nd.textContent") != json.Serialize(prefix))
            throw new Exception("Unexpected blocked suffix result");
        dom("nd.removeEventListener('beforeinput',blockEditEvent)");
        Console.WriteLine("PASS UIA prefix dialog, selection, focus, cover, replacement, moved caret, changed input and timeout without replay");
        scoped=true;
        live=capture(scoped);
        selector=Locate(live,"draftPrefix",prefix,0);
        query.row=selector.row;query.key=selector.key;
        if (!Rows.ViewStep(selector)) throw new Exception("Missing scoped prefix");
        verify();
        checks=0;
        var clock=Stopwatch.StartNew();
        dynamic resultWrite=json.DeserializeObject(json.Serialize(call(false)));
        if (!resultWrite["verified"] || resultWrite["submitted"] || resultWrite["value"] != full ||
            dom("[input,click,enter]") != "[128,0,0]" || dom("nd.textContent") != json.Serialize(full) ||
            cell.Element.Current.BoundingRectangle.Top >= cell.Original.Top || checks<128)
            throw new Exception("Wrong UIA suffix or no soft wrap");
        Console.WriteLine("PASS UIA viewRows wrapped prefix 84 + 128 = 212 in {0} ms, exact suffix, no submit",clock.ElapsedMilliseconds);
    }

    static void CheckContinue(IntPtr handle, UI doc, int pid, Func<string,string> dom)
    {
        var box = new System.Windows.Rect(15,40,500,60);
        if (!Desktop.AccessibleEditor.VerticalGrowth(box,new System.Windows.Rect(15,30,500,70)) ||
            !Desktop.AccessibleEditor.VerticalGrowth(box,new System.Windows.Rect(15,40,500,70)) ||
            Desktop.AccessibleEditor.VerticalGrowth(box,new System.Windows.Rect(15,30,501,70)) ||
            Desktop.AccessibleEditor.VerticalGrowth(box,new System.Windows.Rect(15,30,500,60)) ||
            Desktop.AccessibleEditor.VerticalGrowth(box,new System.Windows.Rect(15,30,500,75)))
            throw new Exception("Wrong wrap geometry");
        string full = String.Concat(Enumerable.Repeat("测试中文，Text 3.14！AB 中文。",14)).Substring(0,212);
        var prefix = full.Substring(0,90);
        dom(@"document.body.innerHTML='<main style=""position:fixed;left:10px;bottom:100px;display:flex;align-items:flex-start""><div contenteditable style=""font:13px/18px Arial;width:515px;min-height:36px;overflow-wrap:anywhere""><p class=empty data-placeholder=Compose><br></p></div><span style=""margin-top:14px"">Post</span></main>';
            const field=document.querySelector('div'), para=field.firstChild;input=click=enter=0");
        Task.Delay(250).Wait();
        var original = Rows.Capture(doc,pid,"fixture",true);
        var empty = Locate(original,"draft","Compose",0);
        var label = original.Resolve(empty);
        var start = new Desktop.Diagnostic();
        var field = Desktop.DraftEditor(doc,pid,label);
        if (Desktop.ProxyPoint(handle,pid,label,field,true,start,TestHit(handle,label)) == null)
            throw new Exception("Unbound initial placeholder");
        start.NativeEditor.Write(handle,pid,prefix,()=>{},()=>{original.Resolve(empty);},
            dy=>original.CheckDraftPeers(empty,label,dy),null);
        if (dom("field.textContent") != json.Serialize(prefix) || dom("[input,click,enter]") != "[90,0,0]")
            throw new Exception("Initial prefix not delivered");
        dom("input=0");
        Task.Delay(250).Wait();
        var live = Rows.Capture(doc,pid,"fixture",true);
        var selector = Locate(live,"draftPrefix",prefix,0);
        var cell = live.Resolve(selector);
        if (cell.Original.Height < 32 || cell.Original.Height <= label.Original.Height) throw new Exception("Prefix did not wrap");
        var query = new Step { op="draftPrefix", row=selector.row, key=selector.key, expect=prefix };
        Desktop.ValidatePrefix(query);
        var center = Desktop.Center(cell);
        if (Desktop.PrefixPoint(handle,cell) != center) throw new Exception("Unexpected initial obstruction");
        Func<int, int, IntPtr> cover = (x,w) => CoverLabel(handle,cell,x,w);
        Action<IntPtr> close = h => CloseCover(handle,h);
        var popup = cover(center.X-25,50);
        try { CheckObscuredPrefix(handle,pid,dom,live,selector,cell,query,prefix,full,cover,close); }
        finally { close(popup); }
    }

    // Keep the HWND on the fixture's pumping UI thread. A window on
    // the UIA caller thread can block accessibility notifications.
    static IntPtr CoverLabel(IntPtr handle, Rows.Cell cell, int x, int width)
    {
        return (IntPtr)Control.FromHandle(handle).Invoke(new Func<IntPtr>(() => {
            var h = CreateWindowEx(0x8000088,"BUTTON","",unchecked((int)0x80000000),x,(int)cell.Bounds.Top-2,
                width,(int)cell.Bounds.Height+5,IntPtr.Zero,IntPtr.Zero,GetModuleHandle(null),IntPtr.Zero);
            if (h == IntPtr.Zero) throw new Exception("No test overlay");
            ShowWindow(h,8); // SW_SHOWNA, preserve the editor's native focus.
            return h;
        }));
    }

    static void CloseCover(IntPtr handle, IntPtr h)
    {
        Control.FromHandle(handle).Invoke(new Action(() => {
            if (!DestroyWindow(h)) throw new Exception("Overlay did not close");
        }));
    }

    static void CheckObscuredPrefix(IntPtr handle, int pid, Func<string,string> dom, Rows live, Step selector,
        Rows.Cell cell, Step query, string prefix, string full, Func<int,int,IntPtr> cover, Action<IntPtr> close)
    {
        var center = Desktop.Center(cell);
        var point = Desktop.PrefixPoint(handle,cell);
        var originalFocus = Desktop.PrefixFocus(handle,pid,cell);
        int attempts = 0;
        var alternative = Desktop.PrefixPoint(handle,cell,null,p=>{ ++attempts; return p != point; });
        if (attempts != 2 || point == alternative || Desktop.PrefixFocus(handle,pid,cell) != originalFocus)
            throw new Exception("Unstable alternative point");
        if (Desktop.PrefixPoint(handle,cell,point,p=>{throw new Exception("Re-selected point");}) != point)
            throw new Exception("Binding changed");
        if (Vision.PointOwner(handle,center) != "other_top_same_process" || point.X >= center.X-25 ||
            Vision.PointOwner(handle,point) != null) throw new Exception("Wrong visible point " + point + " center=" + center +
                " owner=" + Vision.PointOwner(handle,center) + " cover=" + Vision.Cover(handle,new Rectangle(center,new Size(1,1))));
        Func<Desktop.AccessibleEditor> probe = () => {
            Desktop.PrefixPoint(handle,cell,point);
            var report = new Desktop.Diagnostic();
            var native = TestHit(handle,live.Resolve(selector),point);
            var hit = UI.FromPoint(new System.Windows.Point(point.X,point.Y));
            if (Desktop.ProxyPoint(handle,pid,cell,hit,true,report,native,prefix,point) == null)
                throw new Exception("Prefix probe " + json.Serialize(report));
            return report.NativeEditor;
        };
        var verified = probe();
        string id;
        var receipt = Rows.PrefixReceipt("fixture",query,verified.BindPrefix(),7,out id);
        query.op = "continueDraft"; query.text = full; query.snapshot = id;
        Desktop.ValidatePrefix(query);
        var prior = (Desktop.AccessibleEditor.NativePrefix)receipt.TakePrefix("fixture",query,7);
        if (prior.Point != point) throw new Exception("Point changed in receipt");
        var shifted = cover(point.X-3,7);
        try {
            if (Desktop.PrefixPoint(handle,cell) == point) throw new Exception("Shifted cover ignored");
            try { Desktop.PrefixPoint(handle,cell,prior.Point); throw new Exception("Covered binding accepted"); }
            catch (Vision.PointException ex) { if (ex.Reason != "other_top_same_process") throw; }
        } finally { close(shifted); }
        var all = cover((int)cell.Bounds.Left-1,(int)cell.Bounds.Width+3);
        try {
            try { Desktop.PrefixPoint(handle,cell); throw new Exception("Covered text accepted"); }
            catch (Vision.PointException ex) { if (ex.Reason != "other_top_same_process") throw; }
        } finally { close(all); }
        try { receipt.TakePrefix("fixture",query,7); throw new Exception("Prefix replay accepted"); } catch (InvalidOperationException) { }
        Action<string> reject = expected => {
            try { verified.CheckPrefix(expected, stage => {}); } catch (InvalidOperationException) { return; }
            throw new Exception("Unsafe prefix accepted");
        };
        reject(prefix + "1");
        dom("getSelection().collapse(para.firstChild,1)"); Task.Delay(120).Wait(); reject(prefix);
        dom("getSelection().selectAllChildren(para)"); Task.Delay(120).Wait(); reject(prefix);
        dom("getSelection().collapse(para.firstChild,90)"); Task.Delay(120).Wait();
        var next = probe();
        if (!prior.SamePrefixEditor(next) || dom("[input,click,enter]") != "[0,0,0]") throw new Exception("Invalid prefix state");
        int wraps = 0;
        double shift = 0;
        Func<object> resume = () => next.Write(handle,pid,full,()=>{Desktop.PrefixPoint(handle,cell,prior.Point);},()=>{
            if (!prior.SamePrefixEditor(probe())) throw new Exception("Changed focus");
        },dy=>{ live.CheckDraftPeers(selector,cell,dy); if (dy < shift) { ++wraps; shift = dy; } },null);
        dom(@"window.blocked=0; window.blockEdit=e=>{++window.blocked;e.preventDefault()};
            field.addEventListener('beforeinput',window.blockEdit)");
        try { resume(); throw new Exception("Blocked edit reported success"); }
        catch (InvalidOperationException ex)
        {
            if (!ex.Message.StartsWith("Draft may be partial. IA2 stage=readback_timeout, lastVerifiedUtf16=90,") ||
                !ex.Message.Contains("binding=stable, focusedValue=previous, uia=previous") ||
                !ex.Message.Contains("Do not replay.") || ex.Message.Contains(prefix) || ex.Message.Contains("测试中文"))
                throw new Exception("Incomplete or unsafe timeout evidence");
        }
        if (dom("[blocked,input,click,enter]") != "[1,0,0,0]" || dom("field.textContent") != json.Serialize(prefix))
            throw new Exception("Blocked edit was repeated or changed the draft");
        try { receipt.TakePrefix("fixture",query,7); throw new Exception("Timeout receipt replay accepted"); }
        catch (InvalidOperationException) { }
        dom("field.removeEventListener('beforeinput',window.blockEdit)");
        var fresh = probe();
        if (!fresh.BindPrefix().SamePrefixEditor(probe())) throw new Exception("Fresh read changed");
        string newId;
        receipt = Rows.PrefixReceipt("fixture",new Step { op="draftPrefix", row=query.row, key=query.key, expect=prefix },fresh.BindPrefix(),7,out newId);
        if (newId == id) throw new Exception("Reused prefix receipt");
        query.snapshot = newId;
        prior = (Desktop.AccessibleEditor.NativePrefix)receipt.TakePrefix("fixture",query,7);
        next = probe();
        if (!prior.SamePrefixEditor(next)) throw new Exception("Changed target after fresh receipt");
        Console.WriteLine("PASS IA2 blocked beforeinput once, no replay, no submit, redacted timeout and fresh receipt");
        var timer = Stopwatch.StartNew();
        var result = resume();
        dynamic data = json.DeserializeObject(json.Serialize(result));
        if (!data["verified"] || data["submitted"] || data["value"] != full || dom("field.textContent") != json.Serialize(full) ||
            dom("[input,click,enter]") != "[122,0,0]" || cell.Element.Current.BoundingRectangle.Height <= cell.Original.Height ||
            wraps < 1 || Math.Abs(shift - (cell.Element.Current.BoundingRectangle.Top-cell.Original.Top)) > 1)
            throw new Exception("Wrong continuation or no soft wrap");
        Console.WriteLine("PASS IA2 center covered, point pinned, 90 + 122 = 212 in {0} ms, {1} upward wraps, moved/full cover, wrong prefix, caret, selection, replay rejected", timer.ElapsedMilliseconds,wraps);
    }

    static void CheckMenu(IntPtr handle, UI doc, int pid, Func<string, string> dom)
    {
        dom("document.querySelectorAll('section').forEach(s=>s.remove());window.scrollTo(0,0)");
        Task.Delay(200).Wait();
        var before = Rows.Capture(doc, pid, "fixture", true);
        var trigger = Locate(before, "hover", "更多操作", 1);
        Desktop.ValidateMenu(trigger);
        var cell = before.Resolve(trigger);
        var point = Desktop.Center(cell);
        Desktop.WebPointer(handle, cell, point, false);
        Task.Delay(650).Wait();
        var after = Rows.Capture(doc, pid, "fixture", menuView: true);
        dynamic menu = json.DeserializeObject(json.Serialize(after.MenuItems(before, trigger, point, 7)));
        if (!menu["verified"])
        {
            var triggerAfter = Locate(after, "hover", "更多操作", 1);
            Console.WriteLine("DOM={0}, sameRow={1}, menu={2}", dom("getComputedStyle(document.querySelector('aside')).display"),
                triggerAfter.row == trigger.row, json.Serialize(after.Page(new Step { text = "测试菜单" })));
        }
        if (!menu["verified"] || menu["items"].Length != 2 || menu["items"][1]["name"] != "测试菜单 B")
            throw new Exception("Unexpected menu: " + json.Serialize(menu));
        var item = menu["items"][1];
        var step = new Step { op = "clickMenu", row = item["row"], key = item["key"], name = item["name"], snapshot = menu["snapshot"] };
        Desktop.ValidateMenu(step);
        Action reject = () => {
            try { after.TakeMenu("fixture", step); }
            catch (InvalidOperationException) { return; }
            throw new Exception("Accepted mismatched or spent menu");
        };
        step.key += ".0";
        reject();
        step.key = item["key"];
        reject();
        after = Rows.Capture(doc, pid, "fixture", menuView: true);
        menu = json.DeserializeObject(json.Serialize(after.MenuItems(before, trigger, point, 7)));
        step.snapshot = menu["snapshot"];
        var receipt = after.TakeMenu("fixture", step);
        reject();
        var fresh = Rows.Capture(doc, pid, "fixture", true);
        fresh.Resolve(receipt.Trigger);
        var choice = fresh.Resolve(step);
        Desktop.WebPointer(handle, choice, Desktop.Center(choice), false);
        Task.Delay(100).Wait();
        Desktop.WebPointer(handle, fresh.Resolve(step), Desktop.Center(choice), true);
        Task.Delay(250).Wait();
        if (dom("[click, selected, enter]") != json.Serialize(new object[] { 1, "测试菜单 B", 0 }))
            throw new Exception("Wrong click count or menu target");
        Console.WriteLine("PASS second same-name hover, 2 items, one click on B, rejected forged and reused receipt");
    }

    static void CheckLinkedImage(IntPtr handle, UI doc, int pid, Func<string,string> dom)
    {
        dom(@"document.body.innerHTML=`<style>nav,nav a{display:flex;align-items:center;gap:18px}
            nav a{width:160px;height:44px;justify-content:center}nav [role=img]{width:28px;height:28px;background:blue}
            nav{position:absolute;left:24px;top:30px;font:14px Arial}</style>
            <nav><a href='#' aria-label='Overview'><img role='img' src='data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw=='></a>
            <span>Map</span><span>Jobs</span><span>Fleet</span><span>Queue</span><span>Logs</span><span>Help</span></nav>
            <div role=group style='position:absolute;top:120px'><button>Other row</button></div>`;
            window.scrollTo(0,0);input=click=enter=0");
        Task.Delay(220).Wait();
        var page = Rows.Capture(doc,pid,"fixture");
        var link = Locate(page,"hitInfo","Overview",0);
        var live = Rows.Capture(doc,pid,"fixture",true);
        var cell = live.Resolve(link);
        var p = Desktop.Center(cell);
        var point = new System.Windows.Point(p.X,p.Y);
        var diag = Desktop.InspectPoint(doc,pid,live,link,c=>UI.FromPoint(point));
        var nav = Locate(page,"refreshRows","Jobs",0);
        var other = Locate(page,"refreshRows","Other row",0);
        if (cell.Type != "Hyperlink" || diag.reason != "point_matched" || diag.hitType != "Image" || diag.binding != "label")
            throw new Exception("Expected image inside navigation link: " + diag.hitType + "/" + diag.reason);
        var both = new[] { nav, other };
        foreach (var steps in new[] { new[] { nav }, both, new[] { Locate(page,"refreshRows","Overview",0) } })
        {
            var baseline = page;
            dynamic result = json.DeserializeObject(json.Serialize(Rows.Refresh(doc,pid,handle,"fixture",steps,ref baseline)));
            if (!result["verified"] || result["scope"] != "subtree" || result["rows"].Length != steps.Length ||
                result["rows"][0]["cells"].Length != 7 || result["rows"][0]["cells"][0]["type"] != "Hyperlink" ||
                result["rows"][0]["row"] != nav.row || baseline != page) throw new Exception("Link icon: "+result["reason"]);
        }
        Action<string> reject = why => {
            var baseline = page;
            var response = json.Serialize(Rows.Refresh(doc,pid,handle,"fixture",both,ref baseline));
            dynamic result = json.DeserializeObject(response);
            if (result["verified"] || result["rows"].Length != 0 || result["reason"] != why || baseline != null ||
                !result["needsFreshRows"] || result["snapshot"] != null || response.Contains("secret") ||
                (why == "covered" && (result["failedStepIndex"] != 0 || result["failedCellIndex"] != null)) ||
                (why == "image_mismatch" && (result["failedStepIndex"] != 0 || result["failedCellIndex"] != 0)))
                throw new Exception("Expected " + why + ", got " + result["reason"]);
        };
        var cover = CoverLabel(handle,cell,p.X-8,16);
        try { reject("covered"); } finally { CloseCover(handle,cover); }
        Action<string> change = script => {
            dom("((a,i)=>{" + script + "})(document.querySelector('a'),document.querySelector('a img'))");
            Task.Delay(150).Wait();
        };
        // Same dimensions, same role and process, but the image belongs to a sibling.
        change(@"let r=i.getBoundingClientRect(),s=i.cloneNode(true);s.id='shield';
            s.style.cssText='position:fixed;z-index:10;top:'+r.top+'px;left:'+r.left+'px;width:28px;height:28px;background:red';
            document.body.appendChild(s)");
        if (dom(@"(()=>{const r=document.querySelector('a').getBoundingClientRect();
            return document.elementFromPoint(r.x+r.width/2,r.y+r.height/2).id})()") != json.Serialize("shield"))
            throw new Exception("Missing HTML cover");
        reject("image_mismatch");
        change("document.getElementById('shield').remove();i.tabIndex=0");
        reject("image_mismatch");
        change("i.removeAttribute('tabindex');i.id='secret'");
        reject("image_mismatch");
        change("i.removeAttribute('id');i.setAttribute('aria-label','secret')");
        reject("missing_or_protected");
        change("i.removeAttribute('aria-label');i.replaceWith(i.cloneNode(true))");
        reject("image_changed");
        change("a.replaceWith(a.cloneNode(true))");
        reject("cell_replaced");
        change("a.parentNode.appendChild(a)");
        reject("anchor_changed");
        if (dom("[input,click,enter]") != "[0,0,0]") throw new Exception("Unexpected input during refresh");
        Console.WriteLine("PASS 7 cells, Image inside Hyperlink, hitInfo and single/paired refreshRows, native + sibling cover, focusable, sensitive, image/link replacement rejected");
        CheckPointFailure(handle,doc,pid,dom);
    }

    static void CheckPointFailure(IntPtr handle, UI doc, int pid, Func<string,string> dom)
    {
        // An image extending outside its link has no verified icon binding.
        dom(@"document.body.innerHTML=`<style>nav{display:flex;align-items:center;gap:25px}
            nav a{display:flex;align-items:center;width:80px;height:30px}
            nav [role=img]{width:48px;height:46px;background:blue}</style>
            <div role=group><span>Other row</span></div>
            <nav><span>First</span><a href='#' aria-label='Reports'><span role=img></span></a><span>Last</span></nav>`");
        Task.Delay(200).Wait();
        var page = Rows.Capture(doc,pid,"fixture");
        var nav = Locate(page,"refreshRows","First",0);
        var other = Locate(page,"refreshRows","Other row",0);
        var link = Locate(page,"read","Reports",0);
        if (link.row != nav.row || page.Resolve(link).Icon != null) throw new Exception("Expected unbound image");
        foreach (var steps in new[] { new[] { nav }, new[] { other, nav } })
        {
            var baseline = page;
            var result = json.Serialize(Rows.Refresh(doc,pid,handle,"fixture",steps,ref baseline));
            var expected = json.Serialize(new { readOnly=true, verified=false, scope="subtree", reason="point_mismatch",
                failedStepIndex=steps.Length-1, failedCellIndex=1, detail="unbound_image", needsFreshRows=true,
                snapshot=(string)null, rows=new object[0] });
            if (baseline != null || result != expected) throw new Exception("Unexpected point failure fields or values");
        }
        var fresh = Rows.Capture(doc,pid,"fixture");
        if (Locate(fresh,"read","First",0).row != nav.row || dom("[input,click,enter]") != "[0,0,0]")
            throw new Exception("Fresh recovery or no-input check failed");
        // The visible text is still in the tree, but its center hits an unnamed sibling.
        dom(@"document.body.innerHTML=`<div role=group style='position:relative;width:220px'>
            <span>Plain text</span><span role=img style='position:absolute;inset:0;background:red'></span></div>`");
        Task.Delay(200).Wait();
        page = Rows.Capture(doc,pid,"fixture");
        var plain = Locate(page,"refreshRows","Plain text",0);
        var failure = json.Serialize(Rows.Refresh(doc,pid,handle,"fixture",new[] { plain },ref page));
        if (page != null || failure != json.Serialize(new { readOnly=true, verified=false, scope="subtree",
            reason="point_mismatch", failedStepIndex=0, failedCellIndex=0, detail="role_mismatch",
            needsFreshRows=true, snapshot=(string)null, rows=new object[0] }))
            throw new Exception("Expected a redacted role mismatch");
        Console.WriteLine("PASS point_mismatch single/paired, unbound image and text role, exact failure fields, fresh rows, no input");
    }

    static void CheckRefresh(IntPtr handle, UI doc, int pid, Func<string,string> dom, bool grouped = true)
    {
        dom(@"document.body.innerHTML=`<main style='position:absolute;left:10px;top:10px;font:12px/24px Arial;white-space:nowrap'>
            <style>main [role=group]{display:flex;width:400px;height:26px;padding:0;min-height:0;margin:0 0 8px}
            main [role=group] span{width:120px}main small{display:inline-block;width:24px;font:9px/12px Arial}</style>
            <div role=group><span>North station</span><span>Ready</span></div>
            <div role=group><span>South station</span><span>Pending</span></div>
            <p style='display:grid;grid-template-columns:" + (grouped ? "480px" : "repeat(24,24px)") + @"'>" +
            (grouped ? @"${Array.from({length:120},(_,i)=>'<span role=group>'+Array.from({length:20},(_,j)=>
                '<small>'+(20*i+j)+'</small>').join('')+'</span>').join('')}" :
                @"${Array.from({length:624},(_,i)=>'<small>'+i+'</small>').join('')}") + @"</p></main>`;window.scrollTo(0,0)");
        Task.Delay(250).Wait();
        string[] names = { "North station", "South station" };
        var filters = names.Select(n => new Step { text=n }).ToArray();
        Func<dynamic,string,string,bool> matches = (row,expected,status) => {
            var values = ((object[])row["cells"]).Cast<dynamic>().Select(c => (string)c["name"]).ToArray();
            return values.Count(s => s == expected) == 1 && values.Contains(status);
        };
        Rows page = null;
        Func<Step[]> anchors = () => names.Select(n => {
            var cell = Locate(page,"refreshRows",n,0);
            return new Step { op="refreshRows", row=cell.row, key=cell.key };
        }).ToArray();
        var baseline = new long[5];
        var hot = new long[5];
        var changes = new long[5];
        var clock = new Stopwatch();
        Step[] steps = null;
        Action<string,string,int> refresh = (scope, status, index) => {
            clock.Restart();
            var result = Rows.Refresh(doc,pid,handle,"fixture",steps,ref page);
            clock.Stop();
            if (scope == "subtree") hot[index] = clock.ElapsedMilliseconds;
            else changes[index] = clock.ElapsedMilliseconds;
            dynamic check = json.DeserializeObject(json.Serialize(result));
            bool valid = status != null;
            if (check["verified"] != valid || check["rows"].Length != (valid ? 2 : 0) ||
                (valid && (check["scope"] != scope || !matches(check["rows"][0],names[0],status) ||
                    !matches(check["rows"][1],names[1],"Pending"))))
                throw new Exception("refreshRows " + scope + "/" + index + " " + check["reason"] + " " + check["scope"]);
        };
        for (int i = 0; i < hot.Length; ++i)
        {
            if ((i & 1) == 1) refresh("subtree","Ready",i);
            clock.Restart();
            var full = Rows.Capture(doc,pid,"fixture");
            var filtered = filters.Select(full.Page).ToArray();
            clock.Stop();
            baseline[i] = clock.ElapsedMilliseconds;
            dynamic data = json.DeserializeObject(json.Serialize(filtered));
            if (!matches(data[0]["rows"][0],names[0],"Ready") || !matches(data[1]["rows"][0],names[1],"Pending"))
                throw new Exception("refreshRows baseline incomplete");
            if (i == 0) { page = full; steps = anchors(); }
            if ((i & 1) == 0) refresh("subtree","Ready",i);
        }
        if (!grouped)
        {
            Console.WriteLine("PASS refreshRows flat 624 ms full={0} pair={1}", String.Join(",",baseline),String.Join(",",hot));
            return;
        }
        dom("document.querySelector('div span:last-child').textContent='Complete'");
        Task.Delay(180).Wait();
        refresh("window","Complete",0);
        string[] mutations = {
            "r.style.transform='translateX(12px)'",
            "r.append(r.firstElementChild.cloneNode(true))",
            "r.replaceWith(r.cloneNode(true))"
        };
        for (int i = 0; i < mutations.Length; ++i)
        {
            steps = anchors();
            dom("(r=>{" + mutations[i] + "})(document.querySelector('div'))");
            Task.Delay(180).Wait();
            refresh("none",null,i+1);
            if (i == 1) { dom("document.querySelector('div span:last-child').remove()"); Task.Delay(170).Wait(); }
            page = Rows.Capture(doc,pid,"fixture");
        }
        steps = anchors();
        var label = page.Resolve(new Step { op="read", row=steps[1].row, key=steps[1].key });
        var popup = CoverLabel(handle,label,(int)label.Bounds.Left-2,(int)label.Bounds.Width+5);
        try
        {
            if (Vision.PointOwner(handle,Desktop.Center(label)) != "other_top_same_process") throw new Exception("Missing refresh overlay");
            refresh("none",null,4);
        }
        finally { CloseCover(handle,popup); }
        Console.WriteLine("PASS refreshRows 120x20 ms full={0} pair={1} change/move/duplicate/clone/cover={2}",
            String.Join(",",baseline),String.Join(",",hot),String.Join(",",changes));
    }

    static void CheckFlyout(IntPtr handle, UI doc, int pid, Func<string, string> dom)
    {
        dom(@"document.body.innerHTML=`<style>main{position:absolute;top:200px;left:490px;line-height:30px}
            nav{position:absolute;right:100%;bottom:0;display:none;width:450px;grid-template-columns:repeat(3,150px)}
            nav a{text-align:center} main:hover nav{display:grid}</style>
            <a href='#'>原有链接</a><main><span>操作组</span><nav></nav></main>`;
            const m=document.querySelector('nav');for(let i=0;i<15;i++)m.insertAdjacentHTML('beforeend',
              `<a href='#' aria-disabled='${i===12}'><span>项目 ${i}</span></a>`);
            m.parentNode.onmouseover=()=>m.style.display='grid';
            m.onclick=e=>{e.preventDefault();selected=e.target.textContent};click=0");
        Task.Delay(250).Wait();
        var page = Rows.Capture(doc, pid, "fixture");
        var trigger = Locate(page, "hover", "操作组", 0);
        var live = page.TryBranch(doc, pid, "fixture", trigger) ?? Rows.Capture(doc, pid, "fixture", true);
        var cell = live.Resolve(trigger);
        var point = Desktop.Center(cell);
        Desktop.WebPointer(handle, cell, point, false);
        Task.Delay(300).Wait();
        var after = Rows.Capture(doc, pid, "fixture", menuView:true);
        dynamic menu = json.DeserializeObject(json.Serialize(after.MenuItems(live, trigger, point, 7, page)));
        if (!menu["verified"] || menu["items"].Length != 14 || menu["items"][0]["type"] != "Hyperlink" ||
            json.Serialize(menu).Contains("项目 12\"") || json.Serialize(menu).Contains("原有链接"))
            throw new Exception("Unexpected link menu " + json.Serialize(menu) + json.Serialize(after.Page(new Step { limit = 3 })));
        var item = menu["items"][0];
        var step = new Step { op = "clickMenu", row = item["row"], key = item["key"], name = item["name"], snapshot = menu["snapshot"] };
        var receipt = after.TakeMenu("fixture", step);
        var fresh = Rows.Capture(doc, pid, "fixture", true);
        fresh.Resolve(receipt.Trigger);
        var choice = fresh.Resolve(step);
        var at = Desktop.Center(choice);
        if (point.X - at.X < 320 || point.Y <= at.Y) throw new Exception("Test layout too small");
        var response = Desktop.ChooseMenu(handle, fresh.Resolve(step), at);
        if (!json.Serialize(response).Contains("UIA")) throw new Exception("Expected a single UIA link invocation");
        Task.Delay(150).Wait();
        if (dom("[click,selected]") != json.Serialize(new object[] {1, "项目 0"})) throw new Exception("Wrong link");
        dom("document.querySelector('nav a').textContent='Replacement'");
        Task.Delay(150).Wait();
        try { fresh.Resolve(step); throw new Exception("Replaced link accepted"); } catch (InvalidOperationException) { }
        Console.WriteLine("PASS 3-column hover, 14 links, disabled skipped, left {0}px, stale rejected", point.X-at.X);
    }

    static void CheckNavigation(UI doc, int pid, Func<string,string> dom)
    {
        dom(@"document.body.innerHTML='<nav role=menu><div role=menuitem aria-label=Reports><span role=group aria-label=Details>Documents</span></div><div role=menuitem aria-label=Tools><span role=group aria-label=Actions>Utilities</span></div></nav>';click=0");
        Task.Delay(220).Wait();
        var page = Rows.Capture(doc,pid,"fixture",true);
        var request = Locate(page,"hitInfo","Reports",0);
        var item = page.Resolve(request);
        var group = page.Resolve(Locate(page,"hitInfo","Details",0));
        var other = page.Resolve(Locate(page,"hitInfo","Actions",0));
        if (item.Type != "MenuItem" || group.Type != "Group" || other.Type != "Group")
            throw new Exception("Wrong navigation fixture " + item.Type + " " + group.Type);
        var nested = Desktop.InspectPoint(doc,pid,page,request,c=>group.Element);
        var adjacent = Desktop.InspectPoint(doc,pid,page,request,c=>other.Element);
        if (nested.pointMatched || nested.hitType != "Group" || adjacent.pointMatched || dom("click") != "0")
            throw new Exception("Ambiguous navigation group accepted");
        Console.WriteLine("PASS MenuItem vs Group, child and adjacent group do not authorize a click");
    }

    static void CheckBoxes(UI doc, int pid, Func<string, string> dom)
    {
        dom(@"document.body.innerHTML=`<p>样品A<input type='checkbox'></p><p>样品B<input type='checkbox'></p>`;click=0");
        Task.Delay(250).Wait();
        var live = Rows.Capture(doc, pid, "fixture", true);
        dynamic page = json.DeserializeObject(json.Serialize(live.Page(new Step { text = "样品B" })));
        var line = page["rows"][0];
        var item = ((object[])line["cells"]).Cast<dynamic>().Single(c => c["type"] == "CheckBox");
        if (item["name"] != "" || item["state"] != "Off") throw new Exception("Anonymous checkbox missing");
        var step = new Step { op="toggle", type="CheckBox", row=line["row"], key=item["key"], expect="Off", text="On" };
        var target = live.Resolve(step);
        Desktop.ToggleCell(target, step, () => live.Resolve(step));
        try { Desktop.ToggleCell(target, step, () => live.Resolve(step)); throw new Exception("Repeated toggle"); } catch (InvalidOperationException) { }
        if (dom("[click,...Array.from(document.querySelectorAll('input')).map(e=>e.checked)]") != "[1,false,true]")
            throw new Exception("Wrong selection");
        Console.WriteLine("PASS unnamed checkbox, single On and wrong-state rejection");
    }

    static void CheckScrolling(UI doc, int pid, Func<string, string> dom)
    {
        dom(@"document.body.innerHTML=`<nav role='tablist'><button role='tab' aria-selected='true'>Overview</button>
          <button role='tab' aria-selected='false'>Changes</button></nav><main style='overflow:auto;height:160px'>
          <header>Test header</header><div style='height:560px'></div>
          <section><div contenteditable data-placeholder='Notes'></div><button>Review</button></section></main>`;
          document.querySelector('main').scrollTop=900; input=click=enter=0");
        Task.Delay(220).Wait();
        var page = Rows.Capture(doc,pid,"fixture",true);
        var request = new Step { op="editorInfo", name="Notes" };
        var field = Desktop.InspectPoint(doc,pid,page,request,c=>c.Element);
        if (!field.pointMatched || field.reason != "chromium_candidate" || field.row == null || field.key == null)
            throw new Exception("Scrolled placeholder " + json.Serialize(field));
        var tab = Desktop.InspectPoint(doc,pid,page,new Step { op="hitInfo", name="Overview" },c=>c.Element);
        var inactive = Desktop.InspectPoint(doc,pid,page,new Step { op="hitInfo", name="Changes" },c=>c.Element);
        if (tab.selected != true || inactive.selected != false) throw new Exception("Tab state " + json.Serialize(new[] {tab,inactive}));
        request.row = field.row; request.key = field.key;
        if (dom("document.querySelector('main').scrollTop>0") != "true") throw new Exception("Fixture never scrolled");
        dom("document.querySelector('main').scrollTop=0;document.querySelector('section').remove()");
        Task.Delay(350).Wait();
        var stale = Desktop.InspectPoint(doc,pid,Rows.Capture(doc,pid,"fixture",true),request,c=>c.Element);
        if (stale.reason != "row_changed" || stale.pointMatched || stale.key != null || dom("[input,click,enter]") != "[0,0,0]")
            throw new Exception("Stale anchor accepted " + json.Serialize(stale));
        Console.WriteLine("PASS scroll, selected/unselected tabs, simulated hit changes, stale and ambiguous label rejection");
    }

    static void CheckFileRows(UI doc, int pid, Func<string, string> dom)
    {
        const string one = "Build-A_English_Sample_Revision_20261217.zip";
        const string two = "Release_02_Project_Set_Archive_20261218.zip";
        dom(@"document.body.innerHTML=`<main style='font:11px Arial;position:absolute;top:12px;left:14px'>
            <p><a href='#'>" + one + @"</a> <b>12.5 KB</b> <i>2026-12-17 12:00:04</i> <span>已完成</span></p>
            <p><a href='#'>" + two + @"</a> <b>1.2 MiB</b> <i>2026-12-17 12:01:05</i> <span>Ready</span></p>
            <p><a href='#'>" + one + @"</a> <b>12.5 KB</b> <i>2026-12-17 12:02:06</i> <span>已上传</span></p>
            <p><a href='#'>" + two + @"</a> <b>28 KB</b> <span>验证码</span> <em>123456</em></p>
            <p><a href='#'>" + two + @"</a> <input type=password style='height:12px' value='test'></p>
            <p>Archive.zip <b>1 KB</b> <span>正常</span></p></main>`;
            document.querySelectorAll('p').forEach(p=>p.style.lineHeight='32px');
            document.body.append(document.querySelector('main').cloneNode(true));
            document.body.insertAdjacentHTML('afterbegin', '<ul style=""position:absolute;left:495px;top:12px;margin:0;font:11px/32px Arial""><li>09:58:05</li></ul>');");
        Task.Delay(260).Wait();
        var request = new Step { op="fileRows", text=one + "|" + two + "|release.zip|archive.zip" };
        var elapsed = Stopwatch.StartNew();
        string result = json.Serialize(Rows.FileRows(doc, pid, request));
        long ms = elapsed.ElapsedMilliseconds;
        dynamic page = json.DeserializeObject(result);
        if (page["ambiguous"] || page["truncated"] || !page["matched"] || json.Serialize(page["counts"]) != "[2,1,0,0]" ||
            page["rows"][0]["metadata"]["size"] != "12.5 KB" || page["rows"][1]["metadata"]["status"] != "Ready" ||
            page["rows"][2]["metadata"]["time"] != "2026-12-17 12:02:06" || result.Contains(".zip") || result.Contains("123456") ||
            !result.Contains("\"editor\"") || !result.Contains("\"credential\"") || !result.Contains("\"hard_line\""))
            throw new Exception("File comparison failed " + result);
        string standard = json.Serialize(Rows.Capture(doc, pid, "fixture").Page(new Step()));
        if (standard.Contains(one) || standard.Contains(two) || !standard.Contains("Archive.zip"))
            throw new Exception("General row protection changed");
        dom("document.querySelector('main:last-child b').textContent='9 MB'");
        Task.Delay(180).Wait();
        page = json.DeserializeObject(json.Serialize(Rows.FileRows(doc, pid, request)));
        if (!page["ambiguous"] || json.Serialize(page["counts"]) != "[1,1,0,0]") throw new Exception("Conflicting view accepted");
        const string opaque = "ABCDEFGHIJKLMNOPQRSTUVWXYZ123456";
        foreach (string bad in new[] { "*.zip", "secret.txt", "..\\test.csv", "data.exe", "x.zip|x.zip", "token.zip", "part", opaque + ".zip" })
        {
            try { Rows.FileRows(doc, pid, new Step { op="fileRows", text=bad }); throw new Exception("Unsafe filename accepted"); }
            catch (ArgumentException) { }
        }
        dom(@"document.body.innerHTML=`<main style='font:10px Arial;position:absolute;top:8px;left:8px'>
            <p><span role='group' aria-label='Batch " + one + @"'><span>" + one + @"</span></span><b>12 KB</b><i>2026-12-17 10:11:12</i></p>
            <p><span role='group' aria-label='Batch " + two + @"'><span>" + two + @"</span></span><b>45 KB</b><i>2026-12-18 10:11:12</i></p>
            <p><span role='group' aria-label='Batch " + one + @"'><span>" + one + @"</span></span><b>12 KB</b><i>2026-12-19 10:11:12</i></p>
            <p><span contenteditable>" + two + @"</span><b>500 KB</b></p></main>`;
            for (let line of document.querySelectorAll('p')) line.style='height:46px;display:grid;grid-template-columns:250px 52px 120px;align-items:center';
            document.body.append(document.querySelector('main').cloneNode(true));");
        Task.Delay(250).Wait();
        result = json.Serialize(Rows.FileRows(doc, pid, request));
        page = json.DeserializeObject(result);
        if (json.Serialize(page["counts"]) != "[2,1,0,0]" || page["rows"][1]["metadata"]["size"] != "45 KB" ||
            result.Contains("500 KB") || result.Contains(".zip") || page["ambiguous"])
            throw new Exception("Nested name or editable field mishandled " + result);
        dom(@"document.body.innerHTML=`<main style='font:9px/32px Arial;position:absolute;top:8px;left:8px;white-space:nowrap'>
            <p><span>" + one + @"</span> <b>31 KB</b> <i>" + opaque + @"</i></p>
            <p><span>" + two + @"</span> <b>32 KB</b></p>
            <p><span>" + one + @"</span> <b>33 KB</b></p>
            <ul style='position:absolute;top:32px;left:290px;margin:0;padding:0;list-style:none'><li>" + opaque + @"</li></ul>
            <span style='position:absolute;top:66px;left:8px'>" + opaque + @"</span></main>`;
            document.body.append(document.querySelector('main').cloneNode(true));");
        Task.Delay(250).Wait();
        result = json.Serialize(Rows.FileRows(doc, pid, request));
        page = json.DeserializeObject(result);
        if (!page["protectedRows"] || page["ambiguous"] || json.Serialize(page["counts"]) != "[1,1,0,0]" ||
            !page["rows"][0]["metadataWithheld"] || page["rows"][1]["metadata"]["size"] != "32 KB" ||
            result.Contains("31 KB") || result.Contains("33 KB") || result.Contains(opaque) || result.Contains(".zip") ||
            !result.Contains("\"other_group\"") || !result.Contains("\"target_overlap\"") || !result.Contains("\"metadata_withheld\""))
            throw new Exception("Protected peers or overlay mishandled " + result);
        dom(@"document.body.innerHTML=`<ul aria-label='" + one + " " + two + @"' style='font:10px/36px Arial;list-style:none;margin:0;padding:0'>
            <li><span>" + one + @"</span> <b>11 KB</b></li>
            <li><span>" + two + @"</span> <b>22 KB</b></li>
            <li><span>Archive.zip</span> <b>33 KB</b></li></ul>`;");
        Task.Delay(200).Wait();
        result = json.Serialize(Rows.FileRows(doc, pid, request));
        page = json.DeserializeObject(result);
        if (json.Serialize(page["counts"]) != "[1,1,0,0]" || result.Contains(".zip"))
            throw new Exception("Aggregate list name masked known files " + result);
        dom("document.querySelector('ul').setAttribute('aria-label', 'verification code example')");
        Task.Delay(200).Wait();
        result = json.Serialize(Rows.FileRows(doc, pid, request));
        page = json.DeserializeObject(result);
        if (page["matched"] || page["reason"] != "protected_row" || !result.Contains("\"container\"") ||
            !result.Contains("\"spanning_mask\"") || !result.Contains("\"credential\"") || result.Contains("verification") ||
            result.Contains("rect") || result.Contains(".zip") || result.Contains(" KB"))
            throw new Exception("Sensitive parent or diagnostics mishandled " + result);
        // Both tables have row 1 at the same height; the spanning cell also
        // starts there. Neither may supply metadata to the first file.
        dom(@"document.body.innerHTML=`<main style='font:11px/28px Arial;white-space:nowrap'>
            <table aria-label='Samples' style='position:absolute;top:8px;left:8px;border-spacing:0'>
            <tr><th>File</th><th>Size</th><th>Status</th><th>Batch</th></tr>
            <tr><td>sample.zip</td><td>11 KB</td><td>Ready</td><td rowspan='2' style='vertical-align:top'>08:45</td></tr>
            <tr><td>sample.zip</td><td>22 KB</td><td>Pending</td></tr></table>
            <table aria-label='Other' style='position:absolute;top:8px;left:315px;border-spacing:0'>
            <tr><th>Size</th><th>Time</th></tr><tr><td>99 KB</td><td>12:34</td></tr></table></main>`;");
        Task.Delay(220).Wait();
        result = json.Serialize(Rows.FileRows(doc, pid, new Step { op="fileRows", text="sample.zip" }));
        page = json.DeserializeObject(result);
        if (page["ambiguous"] || json.Serialize(page["counts"]) != "[2]" || result.Contains(".zip") ||
            result.Contains("99 KB") || result.Contains("12:34") || result.Contains("08:45") ||
            !result.Contains("11 KB") || !result.Contains("22 KB") || !result.Contains("Ready") || !result.Contains("Pending") ||
            page["rows"][0]["metadata"]["size"] != "11 KB" || page["rows"][1]["metadata"]["status"] != "Pending")
            throw new Exception("Wrong HTML file table association " + result);
        Console.WriteLine("PASS fileRows HTML cells, same-name rows, adjacent table and spanning cell");
        Console.WriteLine("PASS fileRows {0} ms, 2+1 twice, nested rows, masks, aggregate/credential parent, fixed diagnostics", ms);
    }

    static void CheckNotice(UI doc, int pid, Func<string, string> dom)
    {
        dom("document.body.innerHTML='<h2>处理文件</h2><p role=status>Ready</p>'");
        Task.Delay(200).Wait();
        using (var notice = new Desktop.Notice(doc, pid, "处理|完成", () => {},
            () => new[] { "处理文件", "处理图像", "处理密码" }))
        {
            notice.Start();
            dom(@"const msg=document.querySelector('p');msg.textContent='处理文件';
                setTimeout(()=>msg.textContent='处理中',120);setTimeout(()=>msg.textContent='处理密码',310);
                setTimeout(()=>msg.textContent='处理中',480);setTimeout(()=>msg.textContent='已完成',630);
                setTimeout(()=>msg.remove(),920)");
            var notices = notice.Wait(1100);
            var events = notices.Where(n => n.via == "UIA").ToArray();
            if (notice.Frames != 2 || notices.Length != 3 || !notices.Any(n => n.text == "处理图像" && n.via == "OCR") ||
                !events.Select(n => n.text).SequenceEqual(new[] {"处理中", "已完成"}))
                throw new Exception("Wrong transient messages " + json.Serialize(notices));
            Console.WriteLine("PASS static + duplicate + sensitive filtered, two UIA notices {0}/{1} ms + 2 simulated frames", events[0].ms, events[1].ms);
        }
    }

    static void CheckDenseCrop(UI doc, int pid, Func<string,string> dom)
    {
        // Flat lists and absolute-positioned children can both defeat pruning
        // by parent bounds. Only the password itself enters the small crop.
        dom(@"document.body.innerHTML=`<main style='font:10px/11px Arial;position:absolute;top:8px;left:8px;width:640px'>
            ${'<span style=display:inline-block;width:32px;height:18px>A </span>'.repeat(2300)}</main>
            <section role='group' aria-label='Outside' style='position:absolute;top:350px;left:640px;width:40px;height:30px'></section>`");
        Task.Delay(250).Wait();
        var origin = doc.Current.BoundingRectangle;
        var area = new Rectangle((int)origin.Left+7,(int)origin.Top+7,80,55);
        var wide = new Rectangle(area.Left,area.Top,858,164);
        var clock = Stopwatch.StartNew();
        if (Vision.CropMasks(doc,pid,wide).Length != 0) throw new Exception("Unexpected wide crop mask");
        var wideMs = clock.ElapsedMilliseconds;
        clock.Restart();
        if (Vision.CropMasks(doc,pid,area).Length != 0) throw new Exception("Unexpected initial crop mask");
        var first = clock.ElapsedMilliseconds;
        dom(@"document.querySelector('section').innerHTML=`<input type=password style='position:fixed;left:24px;top:25px;width:25px;height:10px'>`");
        Task.Delay(170).Wait();
        clock.Restart();
        var next = Vision.CropMasks(doc,pid,area);
        var scan = clock.ElapsedMilliseconds;
        var field = doc.FindFirst(TreeScope.Descendants,new PropertyCondition(UI.IsPasswordProperty,true));
        var box = field == null ? System.Windows.Rect.Empty : field.Current.BoundingRectangle;
        if (field == null || box.IsEmpty || next.Length != 1 ||
            !next[0].Contains(Rectangle.FromLTRB((int)Math.Floor(box.Left)-area.X,(int)Math.Floor(box.Top)-area.Y,
                (int)Math.Ceiling(box.Right)-area.X,(int)Math.Ceiling(box.Bottom)-area.Y)))
            throw new Exception("Missed out-of-parent password " + area + " " + box + " masks " + String.Join(",",next));
        Console.WriteLine("PASS 2300 labels, 858x164 mask {0} ms, 80x55 before/after new out-of-parent password {1}/{2} ms",wideMs,first,scan);
    }

    // A private desktop has no shared cursor. Test real point ownership,
    // accessible identities and single widget delivery here, and the input
    // clock, crop guards and foreground rejection separately in RowTest.
    static void CheckImage(IntPtr handle, UI doc, int pid, Func<string,string> dom)
    {
        dom(@"document.body.innerHTML=`<section role='dialog' style='display:block;width:410px'>
            <p><span>Caption</span> <span>17:23</span></p><img style='display:block;margin:12px 0' width=120 height=9 onclick='window.cnt++'><p>Section</p></section>
            <section role='dialog'>Separate</section>`;
            window.cnt=0;let c=document.createElement('canvas');c.width=120;c.height=9;
            c.getContext('2d').fillText('Sample graphic',1,8);document.querySelector('img').src=c.toDataURL()");
        var target = new Desktop.Target { Handle=handle, Owner=pid };
        Func<Rows> capture = ()=>Rows.Capture(doc,pid,"fixture",true,imageView:true);
        Task.Delay(260).Wait();
        var live = capture();
        Func<string,RegionAnchor> marker = name=>{
            var item = Locate(live,"regionText",name,0);
            return new RegionAnchor { row=item.row,key=item.key,name=item.name };
        };
        var caption = live.Anchor(marker("Caption"));
        var footer = live.Anchor(marker("Section"));
        var at = new Point((int)caption.Bounds.Left+60,(int)(caption.Bounds.Bottom+footer.Bounds.Top)/2);
        var acc = Desktop.ScreenObject(at);
        int x,y,w,h;
        acc.accLocation(out x,out y,out w,out h,0);
        var area = new Rectangle(x-4,y-5,w+10,h+10);
        var anchors = new[]{marker("17:23"),marker("Section")};
        Func<Desktop.ImageBinding> bind = ()=>Desktop.BindImage(target,live,anchors,area,Point.Empty);
        int rejects = 0;
        Action<Action> reject = action=>{
            try { action(); } catch (InvalidOperationException) { rejects++; return; }
            throw new Exception("Unsafe image at check " + rejects);
        };
        var clock = Stopwatch.StartNew();
        var proof = bind();
        if (!Desktop.BindImage(target,live,new[]{anchors[0]},area,Point.Empty).Dialog) throw new Exception("Unbound dialog");
        if (!proof.Dialog || proof.CenterPoint != new Point(x+w/2,y+h/2) || h >= 16 ||
            json.Serialize(live.Page(new Step())).Contains("Image")) throw new Exception("Expected thin graphic missing from rows");
        reject(()=>Desktop.BindImage(target,live,new[]{anchors[0],marker("Separate")},area,Point.Empty));
        reject(()=>Desktop.BindImage(target,live,anchors,new Rectangle(x+2,y-5,w-6,h+10),Point.Empty));
        live = capture();
        proof.Verify(bind());
        Desktop.SendImage(target,proof);
        long elapsed = clock.ElapsedMilliseconds;
        Task.Delay(180).Wait();
        if (dom("window.cnt") != "1") throw new Exception("Single graphic click failed");
        Action<string> update = js=>{
            if (dom("(()=>{" + js + ";return true})()") != "true") throw new Exception("Image fixture update failed");
            Task.Delay(180).Wait();
            live = capture();
        };
        update("let a=document.querySelector('img');a.replaceWith(a.cloneNode(true))");
        reject(()=>proof.Verify(bind()));
        update("document.querySelector('section').removeAttribute('role');document.querySelector('img').alt=''");
        anchors = new[]{marker("17:23"),marker("Section")};
        var custom = bind();
        if (custom.Dialog) throw new Exception("Expected custom dialog");
        reject(()=>Desktop.BindImage(target,live,new[]{anchors[0]},area,Point.Empty));
        custom.Verify(bind());
        Desktop.SendImage(target,custom);
        Task.Delay(180).Wait();
        if (dom("window.cnt") != "2") throw new Exception("Custom container graphic click failed");
        update("document.body.insertAdjacentHTML('beforeend','<p>17:23</p>')");
        reject(()=>bind());
        update(@"document.body.lastElementChild.remove();let a=document.querySelector('img');
            let button=document.createElement('button');button.style='display:contents';a.replaceWith(button);button.append(a)");
        anchors = new[]{marker("17:23"),marker("Section")};
        reject(()=>bind());
        update(@"let a=document.querySelector('img');a.parentElement.replaceWith(a);
            let r=a.getBoundingClientRect();let b=document.createElement('button');b.textContent='Covered';b.style='position:fixed;margin:0;left:'+r.x+'px;top:'+r.y+'px;width:'+r.width+'px;height:'+r.height+'px';document.body.append(b)");
        anchors = new[]{marker("17:23"),marker("Section")};
        reject(()=>bind());
        update(@"let b=document.body.lastElementChild,i=document.createElement('input');i.type='password';i.style=b.style.cssText;b.replaceWith(i)");
        if (Vision.CropMasks(doc,pid,area).Length == 0) throw new Exception("Missing field protection");
        reject(()=>bind());
        if (dom("window.cnt") != "2" || rejects!=8) throw new Exception("Unexpected graphic delivery");
        Console.WriteLine("PASS {0}x{1} unnamed graphic, two renderers, one click per dialog and custom alt-empty case, first checks {2}ms, {3} rejections",w,h,elapsed,rejects);
    }

    static void CheckRegion(UI doc, int pid, Func<string, string> dom)
    {
        if (!Desktop.ZeroFrameEdit(42,0x40,0,0,0) || !Desktop.ZeroFrameEdit(42,0x440,0,0,0) ||
            Desktop.ZeroFrameEdit(42,0x40,0,1,0) || Desktop.ZeroFrameEdit(42,0x40,0,0,1) ||
            Desktop.ZeroFrameEdit(42,0x40,1,0,0) || Desktop.ZeroFrameEdit(41,0x40,0,0,0) ||
            new[] { 0, 4, 0x44, 0x100040, 0x20000040, 0x20000440 }.Any(state=>Desktop.ZeroFrameEdit(42,state,0,0,0)))
            throw new Exception("Unsafe native frame edit classification");
        dom(@"document.body.innerHTML=`<section role='dialog' style='display:block;width:410px'>
            <p>测试附件</p><canvas width=380 height=100></canvas><p style='text-align:right'>支持多种格式</p></section>`");
        Task.Delay(250).Wait();
        var live = Rows.Capture(doc, pid, "fixture", true, imageView: true);
        Func<string,RegionAnchor> marker = label => {
            var item = Locate(live, "regionText", label, 0);
            return new RegionAnchor { row=item.row, key=item.key, name=item.name };
        };
        var anchors = new[] { marker("测试附件"), marker("支持多种格式") };
        var rect = live.RegionBounds(anchors, pid);
        if (rect.Width < 250 || rect.Height < 65) throw new Exception("Wrong OCR region");
        int test = 0;
        Action<Action> reject = action => {
            ++test;
            try { action(); } catch (InvalidOperationException) { return; }
            throw new Exception("Unsafe region accepted at check " + test);
        };
        reject(() => live.RegionBounds(new[] {anchors[0],anchors[0]},pid));
        dom("document.querySelector('canvas').outerHTML='<input type=password style=\"width:320px;height:90px\">'");
        Task.Delay(250).Wait();
        live = Rows.Capture(doc, pid, "fixture", true, imageView: true);
        reject(() => live.RegionBounds(new[] { marker("测试附件"), marker("支持多种格式") }, pid));
        var clock = Stopwatch.StartNew();
        var masks = Vision.CropMasks(doc, pid, rect);
        if (masks.Length == 0 || !masks.SequenceEqual(Vision.CropMasks(doc,pid,rect)))
            throw new Exception("Missing password mask in local region");
        Console.WriteLine("PASS two bounded UIA password mask checks {0} ms",clock.ElapsedMilliseconds);
        var field = doc.FindFirst(TreeScope.Descendants,new PropertyCondition(UI.IsPasswordProperty,true));
        reject(() => Desktop.FrameEdit(doc,pid,field,rect,"test"));
        var leaves = new System.Collections.Generic.HashSet<Tuple<int,int,int,int>>();
        if (!masks.SequenceEqual(Vision.CropMasks(doc,pid,rect,frameLeaves:leaves)) || leaves.Count != 0)
            throw new Exception("Frame check changed password mask");
        Console.WriteLine("PASS read-only frame leaf policy, protected states rejected, page mask preserved");
        dom("document.querySelector('section p').textContent='Password'");
        Task.Delay(150).Wait();
        reject(() => Vision.CropMasks(doc,pid,rect));
        using (var image = new SoftwareBitmap(BitmapPixelFormat.Bgra8, 600, 210, BitmapAlphaMode.Ignore))
        using (var font = new Font("Microsoft YaHei", 32, FontStyle.Regular, GraphicsUnit.Pixel))
        {
            var area = new Rectangle(40, 90, 600, 210);
            Action<string> paint = second => Vision.Paint(image, g => {
                g.Clear(Color.White);
                g.FillRectangle(Brushes.RoyalBlue, 90, 12, 410, 85);
                g.DrawString("点击此处上传文件", font, Brushes.White, 154, 30);
                g.DrawString(second, font, Brushes.Black, 154, 125);
            });
            paint("上传附件");
            clock.Restart();
            var png = Convert.FromBase64String(Vision.CropPng(image));
            long elapsed = clock.ElapsedMilliseconds;
            using (var stream = new MemoryStream(png))
            using (var decoded = new Bitmap(stream))
                if (decoded.Size != area.Size || decoded.GetPixel(100,20).ToArgb() != Color.RoyalBlue.ToArgb())
                    throw new Exception("Wrong crop size or color");
            paint("Password 123456");
            reject(() => Vision.CropPng(image));
            bool redacted;
            var thumb = Vision.PreviewPng(image,new Size(300,105),out redacted);
            using (var stream = new MemoryStream(Convert.FromBase64String(thumb)))
            using (var decoded = new Bitmap(stream))
                if (!redacted || decoded.GetPixel(9,75).ToArgb() != Color.Black.ToArgb() ||
                    decoded.GetPixel(68,12).ToArgb() != Color.RoyalBlue.ToArgb()) throw new Exception("Thumbnail not redacted before scaling");
            var visible = Vision.Uncovered(area, new[] { new Rectangle(area.Left,area.Top+110,600,100) });
            Vision.PaintParts(image, area, visible, (g,source,at) => {
                if (source.Bottom > area.Top+110 || source.Location != area.Location || at != Point.Empty)
                    throw new Exception("Requested masked pixels");
                g.FillRectangle(Brushes.RoyalBlue,new Rectangle(at,source.Size));
            });
            using (var stream = new MemoryStream(Convert.FromBase64String(Vision.CropPng(image))))
            using (var decoded = new Bitmap(stream))
                if (decoded.GetPixel(155,125).ToArgb() != Color.Black.ToArgb()) throw new Exception("Crop field not masked");
            Console.WriteLine("PASS synthetic 600x210 OCR + PNG {0} ms, {1} bytes, credential rejected, redaction verified",elapsed,png.Length);
            paint("上传附件");
            var result = Vision.ReadImage(image, area, "上传");
            if (result.Items.Length != 2 || !result.Items.Any(c => Vision.Normalize(c.name) == "点击此处上传文件"))
                throw new Exception("Missing offline OCR candidate " + json.Serialize(result.Items));
            string name = result.Items[0].name, id;
            reject(() => result.Unique("上传"));
            var receipt = Rows.RegionReceipt("fixture", result, out id);
            var selected = receipt.TakeRegion("fixture", id);
            reject(() => receipt.TakeRegion("fixture", id));
            selected.Recheck(Vision.ReadImage(image, area, "上传"), name);
            Vision.Paint(image, g => g.FillRectangle(Brushes.Black, 4, 4, 2, 2));
            reject(() => selected.Recheck(Vision.ReadImage(image, area, "上传"), name));
            paint("点击此处上传文件");
            var twins = Vision.ReadImage(image, area, "上传");
            if (twins.Items.Length != 2) throw new Exception("Duplicate OCR labels lost");
            reject(() => twins.Unique(name));
            if (Vision.SafeLabel("上 传 密 码") || Vision.SafeLabel("上传 123456")) throw new Exception("Unfiltered OCR");
            Console.WriteLine("PASS scoped OCR, two candidates, edited pixels, duplicate, password and replay rejected");
        }
    }

#if LOCAL_DESKTOP
    // On a private desktop verify the identities of the WebView2 frame and
    // document in place of the production foreground requirement.
    static void CheckLocal(IntPtr handle, UI doc, int pid, Func<string, string> dom)
    {
        var frame = UI.FromHandle(handle);
        var identity = doc.GetRuntimeId();
        int self = Process.GetCurrentProcess().Id;
        Action check = () => {
            if (frame.Current.ProcessId != self || doc.Current.ProcessId != pid ||
                !identity.SequenceEqual(doc.GetRuntimeId())) throw new Exception("Fixture window changed");
        };
        using (var watch = new Rows.Watch(doc, 1200))
        {
            dom(@"document.body.innerHTML = '<input id=quantity aria-label=Quantity value=1>' +
            '<input type=checkbox aria-label=Black checked id=option>' +
            '<button id=apply>Apply</button><span id=receipt></span>' +
            Array.from({length:240}, (_,i) => '<p>Item '+i+'</p>').join('');
            window.actions=0; window.confirmAction=true;
            apply.onclick=()=>{actions++; if(confirmAction) receipt.textContent='Saved '+actions}; true");
            if (!watch.Until(() => doc.FindFirst(TreeScope.Descendants, new PropertyCondition(UI.NameProperty, "Apply")) != null))
                throw new Exception("Fixture UIA not ready");
        }
        var steps = new[] { new Step { op = "read", name = "Quantity", expect = "1" },
            new Step { op = "requireSelected", name = "Black" }, new Step { op = "click", name = "Apply" },
            new Step { op = "waitFor", name = "Saved 1", waitMs = 900 } };
        Action hit = () => {
            if (dom(@"(()=>{const b=apply.getBoundingClientRect();
                return document.elementFromPoint(b.x+b.width/2,b.y+b.height/2)===apply})()") != "true")
                throw new Exception("Fixture button covered");
            check();
        };
        Func<UI, string> press = button => Desktop.ClickButton(handle, button, (item, point) => hit());
        Action<string> rejected = expected => {
            try { Desktop.VerifiedClick(doc, pid, steps, new Reply(), check, press); }
            catch (InvalidOperationException ex) { if (ex.Message.Contains(expected)) return; throw; }
            throw new Exception("Expected rejection: " + expected);
        };
        steps[0].expect = "2";
        rejected("step 1");
        steps[0].expect = "1";
        Action<string, int, bool> update = (script, buttons, enabled) => {
            using (var watch = new Rows.Watch(doc, 1200))
            {
                dom(script);
                if (!watch.Until(() => {
                    var count = doc.FindAll(TreeScope.Descendants, new PropertyCondition(UI.NameProperty, "Apply")).Count;
                    var box = doc.FindFirst(TreeScope.Descendants, new PropertyCondition(UI.NameProperty, "Black"));
                    return count == buttons && box != null &&
                        ((TogglePattern)box.GetCurrentPattern(TogglePattern.Pattern)).Current.ToggleState ==
                            (enabled ? ToggleState.On : ToggleState.Off);
                })) throw new Exception("Chromium UIA did not expose the requested test state");
            }
        };
        update("document.getElementById('option').checked=false", 1, false);
        rejected("step 2");
        update("document.getElementById('option').checked=true; apply.after(apply.cloneNode(true)); true", 2, true);
        rejected("Ambiguous");
        update("document.querySelectorAll('button')[1].remove(); true", 1, true);
        if (dom("actions") != "0") throw new Exception("Unexpected click");
        // Interleave both methods on the same isolated page. Use the same
        // selection checks, DOM hit test and independently counted clicks.
        Func<UI, string> invoke = button => {
            hit();
            ((InvokePattern)button.GetCurrentPattern(InvokePattern.Pattern)).Invoke();
            return "UIA";
        };
        var times = new long[10];
        var baseline = new long[times.Length];
        int n = 0;
        for (int i = 0; i < times.Length; i++)
        foreach (bool fast in new[] { i % 2 == 0, i % 2 != 0 })
        {
            steps[3].name = "Saved " + (++n);
            var reply = new Reply();
            var timer = Stopwatch.StartNew();
            Desktop.VerifiedClick(doc, pid, steps, reply, check, fast ? press : invoke);
            (fast ? times : baseline)[i] = timer.ElapsedMilliseconds;
            if (reply.results.Count != 2 || !json.Serialize(reply.results).Contains(fast ? "Chromium" : "UIA") ||
                dom("actions") != n.ToString()) throw new Exception("Wrong click method or count: " + json.Serialize(reply));
        }
        rejected("already confirmed");
        dom("window.confirmAction=false");
        steps[3].name = "Never";
        steps[3].waitMs = 75;
        rejected("Outcome unknown");
        if (dom("actions") != (n + 1).ToString()) throw new Exception("Action was repeated");
        Console.WriteLine("Guarded UIA Invoke + receipt (ms): {0}", String.Join(",", baseline));
        Console.WriteLine("PASS guarded Chromium click + receipt (ms): {0}. Bad value, unselected, duplicate, old receipt, no replay.", String.Join(",", times));
    }
#endif

    static void Run(IntPtr handle, Func<string, string> dom, Action restoreOverlap)
    {
        Desktop.Initialize();
        var root = UI.FromHandle(handle);
        var docs = new AndCondition(new PropertyCondition(UI.ControlTypeProperty, ControlType.Document),
            new PropertyCondition(UI.NameProperty, "ND isolated draft"));
        if (dom("document.title === 'ND isolated draft' && document.querySelectorAll('div').length === 5") != "true")
            throw new Exception("Test DOM not ready");
        var doc = root.FindFirst(TreeScope.Descendants, docs);
        if (doc == null)
        {
            // NavigationCompleted can precede Chromium's first UIA tree by a frame.
            Task.Delay(1000).Wait();
            doc = root.FindFirst(TreeScope.Descendants, docs);
        }
        if (doc == null) throw new Exception("Missing Chromium test document in UIA");
        int pid = doc.Current.ProcessId;
#if LOCAL_DESKTOP
        CheckLocal(handle, doc, pid, dom);
#else
        var views = root.FindAll(TreeScope.Descendants,new PropertyCondition(UI.ControlTypeProperty,ControlType.Document));
        if (views.Count != 2) throw new Exception("Missing overlapping Chromium documents");
        var page = Rows.Capture(root,pid,"fixture");
        dynamic view = json.DeserializeObject(json.Serialize(page.Page(new Step { text="请输入" })));
        var surface = ((object[])view["documents"]).Cast<dynamic>().ToArray();
        if (view["documentState"]!="center_hit" || surface.Length != 2 || surface.Count(d=>d["center"]=="renderer_hit") != 1 ||
            surface.Count(d=>d["center"]=="other_child") != 1) throw new Exception("Ambiguous native document surface " + json.Serialize(surface));
        int front = surface.Single(d=>d["center"]=="renderer_hit")["index"];
        foreach (var row in view["rows"]) foreach (var c in row["cells"])
            if (c["name"] == "请输入" && c["document"] != front) throw new Exception("Wrong document binding");
        if (view["total"] < 1 || json.Serialize(surface).Contains("ND ")) throw new Exception("Missing or unredacted document hint");
        Console.WriteLine("PASS two overlapping WebView2 documents, {0} report focus, one native center, scoped cells",
            views.Cast<UI>().Count(d=>d.Current.HasKeyboardFocus));
        CheckDiagnostics(doc, pid, dom);
        Desktop.DraftProgress progress = null;
        UI rearHit = null;
        Func<int, string, object> draft = (index, text) => {
            var step = Locate(Rows.Capture(doc, pid, "fixture"), text == null ? "focusDraft" : "draft", "请输入", index);
            step.text = text;
            step.expect = "";
            Desktop.ValidateDraft(step);
            var fresh = Rows.Capture(doc, pid, "fixture", true);
            var anchor = fresh.Resolve(step);
            var editor = Desktop.DraftEditor(doc, pid, anchor);
            var id = editor.GetRuntimeId();
            var bounds = editor.Current.BoundingRectangle;
            // The foreground policy rejects our hidden desktop. Verify the provider's
            // focus here and keep the native window, caret and text checks intact.
            return Desktop.WebDraft(handle, editor, (TextPattern)editor.GetCurrentPattern(TextPattern.Pattern), anchor, text, () => {
                if (!editor.Current.HasKeyboardFocus)
                {
                    editor.SetFocus();
                    Task.Delay(200).Wait();
                }
            }, focused => {
                Desktop.CheckEditor(editor, pid, bounds, id);
                if (focused && !editor.Current.HasKeyboardFocus) throw new InvalidOperationException("Lost focus");
            }, (label,next) => {
                Desktop.CheckEditor(editor,pid,next,id);
                var point = Desktop.Center(label);
                if (Vision.PointOwner(handle,point) != null) throw new Exception("Outside isolated web editor");
                Desktop.CheckWebLabel(handle,doc,pid,editor,label,()=>rearHit ?? UI.FromPoint(new System.Windows.Point(point.X,point.Y)));
                fresh.CheckDraftPeers(step,anchor,next.Top-bounds.Top);
                bounds = next;
            },progress);
        };
        Action<int> reject = index => {
            try { draft(index, "不会继续"); }
            catch (InvalidOperationException) { return; }
            throw new Exception("Unsafe input accepted");
        };
        reject(1);
        if (dom("input") != "0") throw new Exception("Overwrote existing text");
        const string sample = "你好，Hello 9950！A+B / 3.14。";
        var timer = Stopwatch.StartNew();
        dynamic result = json.DeserializeObject(json.Serialize(draft(0, sample)));
        if (result["value"] != sample || !result["verified"] || result["submitted"]) throw new Exception("Invalid receipt");
        Console.WriteLine("Verified {0} characters in {1} ms", sample.Length, timer.ElapsedMilliseconds);
        reject(1); // The first placeholder disappeared. The same-name draft remains at index 0.
        reject(1); // Selection replaces the caret after the first character in the last editor.
        if (dom("Array.from(document.querySelectorAll('div')).map(e => e.textContent)") != json.Serialize(new[] { sample, "请输入", "不", "不", "" }) ||
            dom("[input, click, enter]") != json.Serialize(new[] { sample.Length + 2, 0, 0 })) throw new Exception("Unexpected DOM contents or events");
        Console.WriteLine("PASS Chromium DOM input, same-name draft, focus transfer, selection, no submit");
        CheckMenu(handle, doc, pid, dom);
        CheckLinkedImage(handle, doc, pid, dom);
        CheckRefresh(handle, doc, pid, dom, false);
        CheckRefresh(handle, doc, pid, dom);
        dom(@"document.body.innerHTML='<style>section{position:fixed;bottom:70px;left:16px;align-items:flex-start} section div{height:48px;width:300px} section div:focus{height:111px} section span{margin-top:6px}</style><section><div contenteditable data-placeholder=请输入></div><span>Post</span></section>';input=click=enter=0");
        Task.Delay(230).Wait();
        var rear = views.Cast<UI>().Single(v=>!v.Equals(doc));
        var item = rear.FindFirst(TreeScope.Descendants,new PropertyCondition(UI.ControlTypeProperty,ControlType.DataItem));
        var freshPage = Rows.Capture(doc,pid,"fixture",true);
        var probe = Locate(freshPage,"editorInfo","请输入",0);
        var entry = freshPage.Resolve(probe);
        var field = Desktop.DraftEditor(doc,pid,entry);
        var owner = new Desktop.Target { Handle=handle, Owner=pid };
        if (item == null || Desktop.StaleWebHit(handle,pid,entry,doc)) throw new Exception("Invalid stale-hit fixture");
        foreach (var stale in new[] { rear,item })
        {
            int reads = 0;
            var recovered = Desktop.InspectPoint(doc,pid,freshPage,probe,c=>++reads == 1 ? stale : reads == 2 ? c.Element : field,owner);
            if (reads != 3 || !recovered.pointMatched || recovered.initialMismatch == null || recovered.reason != "chromium_candidate" ||
                recovered.anchorRenderer != "renderer_hit" || dom("[input,click,enter]") != "[0,0,0]")
                throw new Exception("Stale document recovery failed " + json.Serialize(recovered));
        }
        Console.WriteLine("PASS injected rear Document outside point and DataItem, two fresh reads on front renderer, no input");
        restoreOverlap();
        rearHit = item;
        foreach (bool growth in new[] { true,false })
        {
            progress = new Desktop.DraftProgress();
            CheckRecovery(()=>draft(0,growth ? null : "不会继续"),progress,"stage=after_focus","after_focus",growth);
            if (dom("[input,click,enter,document.activeElement.textContent]") != "[0,0,0,\"\"]")
                throw new Exception("Unexpected UIA input on rejected binding");
        }
        rearHit = null;
        progress = null;
        dom("document.activeElement.blur()");
        Task.Delay(200).Wait();
        Console.WriteLine("PASS UIA draftRecovery rear DataItem after expansion and unchanged bounds, zero input");
        dynamic focusReceipt = json.DeserializeObject(json.Serialize(draft(0,null)));
        if (focusReceipt["written"] || focusReceipt["submitted"] || !focusReceipt["empty"] || !focusReceipt["verified"] || !focusReceipt["expanded"] ||
            dom("[input,click,enter]") != "[0,0,0]") throw new Exception("Unsafe focus-only receipt");
        Console.WriteLine("PASS Chromium UIA focus-only, expanded field, collapsed caret and zero input");
        var expandedPage = Rows.Capture(doc,pid,"fixture",true);
        var after = expandedPage.Resolve(Locate(expandedPage,"editorInfo","请输入",0));
        var expandedField = Desktop.DraftEditor(doc,pid,after);
        if (!expandedField.GetRuntimeId().SequenceEqual(field.GetRuntimeId()) || !expandedField.Current.HasKeyboardFocus ||
            after.Original.Top >= entry.Original.Top) throw new Exception("Expected same expanded focused editor");
        // The rear Document now fills the same bounds. It is no longer
        // outside the point and must be rejected even on the first read.
        if (Desktop.StaleWebHit(handle,pid,after,rear)) throw new Exception("Discarded an overlapping document");
        {
            var stale = item;
            int reads = 0;
            Desktop.CheckWebLabel(handle,doc,pid,expandedField,after,()=>++reads==1 ? stale : reads==2 ? after.Element : expandedField);
            if (reads!=3) throw new Exception("Missing fresh expanded field checks");
            foreach (var sequence in new[] { new[] {stale,stale,expandedField}, new[] {after.Element,stale,expandedField}, new[] {rear,after.Element,expandedField} })
            {
                reads = 0;
                try
                {
                    Desktop.CheckWebLabel(handle,doc,pid,expandedField,after,()=>sequence[reads++]);
                    throw new Exception("Accepted stale expanded editor hit");
                }
                catch (Vision.PointException) { if (reads!=(sequence[0]==rear ? 1 : 2)) throw; }
            }
        }
        dynamic refocus = json.DeserializeObject(json.Serialize(draft(0,null)));
        if (!refocus["alreadyFocused"] || refocus["expanded"] || refocus["written"] || !refocus["empty"] ||
            dom("[input,click,enter]") != "[0,0,0]") throw new Exception("Unexpected refocus or write");
        const string retryNote = "Focused，复核。";
        dynamic rebound = json.DeserializeObject(json.Serialize(draft(0,retryNote)));
        if (!rebound["verified"] || rebound["submitted"] || rebound["value"] != retryNote ||
            dom("[input,click,enter,document.querySelector('div').textContent]") != json.Serialize(new object[] {retryNote.Length,0,0,retryNote}))
            throw new Exception("Expanded editor rebind failed");
        Console.WriteLine("PASS already expanded, fresh rows, stale rear hit + two matches, persistent or late mismatch rejected, one exact draft");
        dom("document.querySelector('div').textContent='';input=0");
        dom("document.activeElement.blur()");
        Task.Delay(200).Wait();
        const string note = "Reply，已收到。";
        dynamic expanded = json.DeserializeObject(json.Serialize(draft(0,note)));
        if (!expanded["verified"] || expanded["value"] != note || expanded["submitted"] ||
            dom("[input,click,enter,document.querySelector('div').textContent]") != json.Serialize(new object[] {note.Length,0,0,note}))
            throw new Exception("Chromium UIA focus expansion failed");
        Console.WriteLine("PASS Chromium UIA expanded Group, translated placeholder, exact mixed text, no submit");
        dom(@"document.body.innerHTML='<section><div contenteditable data-placeholder=请输入></div></section>';input=0;
            document.querySelector('div').oninput=e=>getSelection().collapse(e.target.firstChild,0)");
        Task.Delay(190).Wait();
        progress = new Desktop.DraftProgress();
        CheckRecovery(()=>draft(0,"不会继续"),progress,"Draft may be partial",null,null);
        if (dom("[input,click,enter,document.querySelector('div').textContent]") != json.Serialize(new object[] {1,0,0,"不"}))
            throw new Exception("Chromium UIA moved caret not detected");
        Console.WriteLine("PASS Chromium UIA moved caret stops after one character, no draftRecovery");
        CheckWebContinue(handle,doc,pid,dom);
        CheckAccessible(handle, doc, pid, dom);
        CheckContinue(handle, doc, pid, dom);
        CheckFlyout(handle, doc, pid, dom);
        CheckNavigation(doc, pid, dom);
        CheckBoxes(doc, pid, dom);
        CheckScrolling(doc, pid, dom);
        CheckFileRows(doc, pid, dom);
        CheckNotice(doc, pid, dom);
        CheckDenseCrop(doc, pid, dom);
        using (var sampleImage = new SoftwareBitmap(BitmapPixelFormat.Bgra8,1920,1032,BitmapAlphaMode.Ignore))
        {
            var size = Vision.PreviewSize(new Size(1920,1032));
            Vision.Paint(sampleImage,g=>{ g.Clear(Color.White);g.FillRectangle(Brushes.Black,160,600,400,140); });
            bool hidden;
            var clock = Stopwatch.StartNew();
            var png = Convert.FromBase64String(Vision.PreviewPng(sampleImage,size,out hidden));
            using (var stream = new MemoryStream(png))
            using (var decoded = new Bitmap(stream))
                if (decoded.Size != size || decoded.GetPixel(size.Width/6,size.Height*2/3).ToArgb() != Color.Black.ToArgb() ||
                    decoded.GetPixel(size.Width/2,size.Height/2).ToArgb() != Color.White.ToArgb()) throw new Exception("Lost masked area");
            Console.WriteLine("PASS synthetic 1920x1032 to {0}x{1}, OCR + scale + PNG {2}ms, masked pixels preserved",size.Width,size.Height,clock.ElapsedMilliseconds);
        }
        CheckImage(handle,doc,pid,dom);
        CheckRegion(doc, pid, dom);
#endif
    }

#if !LOCAL_DESKTOP
    // No global keyboard events on a private desktop. Exercise the state
    // machine against real UIA and native focus, moving focus in our own DOM.
    static void CheckTabStops(IntPtr handle, UI doc, int pid, Func<string,string> dom)
    {
        dom(@"document.body.innerHTML='<div>'+Array.from({length:4},()=>'<a style=display:block;width:fit-content href=#>Details</a>').join('')+'</div><button>Action</button><input type=password>';
            document.querySelectorAll('a')[2].focus();");
        Task.Delay(290).Wait();
        var target=new Desktop.Target{Handle=handle,Owner=pid,Started=Desktop.RequireOwnerStart(pid)};
        var links=doc.FindAll(TreeScope.Descendants,new PropertyCondition(UI.ControlTypeProperty,ControlType.Hyperlink));
        if (links.Count!=4) throw new Exception("Missing focus links");
        Func<Rows.Cell,UI> point = c=>{ var p=Desktop.Center(c);return UI.FromPoint(new System.Windows.Point(p.X,p.Y)); };
        Func<UI,Desktop.TabStop> bind = node=>Desktop.FocusedStop(target,node,"Details",point);
        var source=bind(links[2]);
        Action<Action> reject = call=>{ try { call(); } catch(InvalidOperationException) {return;} throw new Exception("Unsafe navigation accepted"); };
        reject(()=>bind(links[1]));
        reject(()=>Desktop.FocusedStop(target,links[2],"Other",point));
        reject(()=>Desktop.FocusedStop(target,links[2],"Details",c=>links[1]));
        int sent=0;
        Func<Desktop.TabStop> current=()=>bind(links[2]);
        var result=Desktop.NavigateOnce(source,current,()=>{
            ++sent;dom("document.querySelectorAll('a')[1].focus()");Task.Delay(160).Wait();
        },()=>Desktop.FocusedStop(target,links[1],null,point));
        if (!json.Serialize(result).Contains("focus_moved") || sent!=1) throw new Exception("Missing movement "+json.Serialize(result));
        reject(()=>Desktop.NavigateOnce(source,()=>bind(links[1]),()=>++sent,current));
        dom("document.querySelector('input').focus()");Task.Delay(130).Wait();
        var password=doc.FindFirst(TreeScope.Descendants,new PropertyCondition(UI.ControlTypeProperty,ControlType.Edit));
        if (password==null || !password.Current.IsPassword) throw new Exception("Missing protected test field");
        reject(()=>Desktop.FocusedStop(target,password,null,point));
        if (sent!=1) throw new Exception("Stale navigation sent");
        Console.WriteLine("PASS 4 links, UIA + native focus, simulated Tab, protected refusal");
    }

    static void CheckViewRecovery(Form form, WebView2 web, WebView2 behind, Desktop.Target target, UI root)
    {
        var frame = Vision.Geometry(target.Handle);
        var first = Desktop.CurrentView(target,frame.ClientRect);
        var handles = root.FindAll(TreeScope.Descendants,new PropertyCondition(UI.ControlTypeProperty,ControlType.Document))
            .Cast<UI>().Select(el=>new IntPtr(el.GetRuntimeId()[1])).Distinct().ToArray();
        if (handles.Length!=2 || !handles.Contains(first.Handle)) throw new Exception("Missing isolated renderer pair");
        var step = new Step {op="viewRows",text="Open sample",expect="First view",waitMs=120};
        Func<Action,dynamic> read = guard=>json.DeserializeObject(json.Serialize(Rows.ReadView(target,step,guard)));
        Action<dynamic,string> refused = (result,reason)=>{
            if (result["verified"] || result["reason"]!=reason || result["rows"].Length!=0 || !result["needsFreshRows"] ||
                json.Serialize(result).Contains("First view") || json.Serialize(result).Contains("Open sample"))
                throw new Exception("Expected empty "+reason+", got "+result["reason"]);
        };
        form.Invoke(new Action(()=>{foreach(var h in handles) ShowWindow(h,0);}));
        var hidden = read(()=>{});
        refused(hidden,"renderer_hidden");
        refused(json.DeserializeObject(json.Serialize(Rows.ReadView(target,
            new Step {op="observeRows",expect="First view",text="Open sample"},()=>{},false))),"renderer_hidden");
        if (!new[]{"on","off","dim","unknown"}.Contains((string)hidden["sessionDisplay"]) ||
            hidden["nextCheck"]!=(hidden["sessionDisplay"]=="off" ? "wait_for_display" : "wait_for_renderer"))
            throw new Exception("Missing session display diagnosis");
        dynamic stale = json.DeserializeObject(json.Serialize(Rows.Capture(root,target.Owner,"fixture").Page(new Step())));
        if (stale["documentState"]!="hidden_only" || !json.Serialize(stale).Contains("Open sample") ||
            Desktop.CurrentView(target,frame.ClientRect).hiddenByParent!=0) throw new Exception("Missing hidden document classification");
        var clock = Stopwatch.StartNew();
        var restore = Task.Run(()=>{Task.Delay(300).Wait();form.Invoke(new Action(()=>ShowWindow(first.Handle,8)));});
        step.waitMs=2200;
        var page = read(()=>{});
        restore.Wait();
        if (!page["verified"] || page["total"]!=1 || !page["readOnly"] || page["view"]["hidden"]!=1 ||
            !json.Serialize(page).Contains("Open sample")) throw new Exception("Failed read-only rebinding "+page["reason"]);
        Console.WriteLine("PASS hidden pair, ordinary rows={0}, display={1}, rebind {2}ms including 300ms hide",
            stale["documentState"],hidden["sessionDisplay"],clock.ElapsedMilliseconds);
        int checks=0;
        refused(read(()=>{if (++checks==2) throw new Vision.PointException("input_changed","view");}),"input_changed");
        foreach (string label in new[]{"First view","Open sample"})
        {
            dynamic selected = json.DeserializeObject(json.Serialize(Rows.CaptureView(target,false).Page(new Step {text=label})));
            var entry = ((object[])selected["rows"][0]["cells"]).Cast<dynamic>().First(c=>c["name"]==label);
            var r = ((object[])entry["rect"]).Select(Convert.ToDouble).ToArray();
            var box = new System.Windows.Rect(r[0],r[1],r[2],r[3]);
            var cell = new Rows.Cell { Original=box, Bounds=box };
            var overlay = CoverLabel(target.Handle,cell,Desktop.Center(cell).X-3,7);
            try { refused(read(()=>{}),"covered"); } finally { CloseCover(target.Handle,overlay); }
        }
        step.expect="Second view";
        refused(read(()=>{}),"landmark_not_unique_or_missing");
        using (var watch = new Rows.Watch(root,1000,true))
        {
            form.Invoke(new Action(()=>{web.Visible=false;behind.Visible=false;}));
            if (!watch.Until(()=>Desktop.CurrentView(target,frame.ClientRect).reason=="no_renderer"))
                throw new Exception("Fixture did not detach WebView2");
        }
        step.waitMs=0;
        refused(read(()=>{}),"no_renderer");
        dynamic detached = json.DeserializeObject(json.Serialize(Rows.Capture(root,target.Owner,"fixture").Page(new Step())));
        if (detached["documentState"]!="none") throw new Exception("Expected detached frame");
        step.waitMs=2200;
        clock.Restart();
        restore=Task.Run(()=>{Task.Delay(300).Wait();form.Invoke(new Action(()=>behind.Visible=true));});
        page=read(()=>{});
        restore.Wait();
        if (!page["verified"] || page["total"]!=1 || !json.Serialize(page).Contains("Open sample"))
            throw new Exception("Missing rebound document "+page["reason"]);
        Console.WriteLine("PASS no renderer to second view {0}ms including 300ms hide, covered cell/landmark, wrong page and user input refused",clock.ElapsedMilliseconds);
        form.Invoke(new Action(()=>{web.Visible=true;web.BringToFront();}));
        Task.Delay(230).Wait();
    }

    // The popup and both Chromium controls live on the same never-displayed
    // desktop. Only the foreground/idle sample is synthetic on that desktop.
    static void CheckObservation(Form form,Desktop.Target target,Func<string,string> dom)
    {
        dom(@"document.body.innerHTML='<b style=position:fixed;top:44px>Overview</b>'+
            '<p style=position:fixed;top:105px>Item A <span>Pending</span></p>'+
            '<p style=position:fixed;top:175px>Item B <span>Ready</span></p>'+
            '<div contenteditable style=position:fixed;top:265px>private-draft</div>'+
            '<p style=position:fixed;top:360px>API key <span>private-field</span></p>'+
            '<input type=password value=private-value>'");
        Task.Delay(220).Wait();
        var frame = Vision.Geometry(target.Handle).ClientRect;
        var overlay = (IntPtr)form.Invoke(new Func<IntPtr>(()=>{
            var h = CreateWindowEx(0x8000088,"STATIC","",unchecked((int)0x80000000),frame.Right-405,
                frame.Bottom-130,405,130,IntPtr.Zero,IntPtr.Zero,GetModuleHandle(null),IntPtr.Zero);
            if (h==IntPtr.Zero) throw new Exception("No notification fixture");
            ShowWindow(h,8);
            return h;
        }));
        try
        {
            var start=new Desktop.WindowState { unlocked=true,minimized=false,foreground=false,front=overlay,
                idleSeconds=90,last=33 }.Evaluate(true,false);
            var step = new Step {op="observeRows",expect="Overview",text="Item"};
            Func<string> observe=()=>json.Serialize(Rows.ReadView(target,step,()=>Desktop.CheckObservation(start,start),false));
            var corner=new Point(frame.Right-35,frame.Bottom-42);
            if (WindowFromPoint(corner)!=overlay) throw new Exception("Missing notification");
            var timer=Stopwatch.StartNew();
            string initial=observe();
            long first=timer.ElapsedMilliseconds;
            dynamic data=json.DeserializeObject(initial);
            if (!data["verified"] || data["foreground"] || data["serverFreshness"]!="unknown" || data["total"]!=2 ||
                !initial.Contains("Pending") || !initial.Contains("Ready") || initial.Contains("private-") ||
                initial.Contains("snapshot") || initial.Contains("\"row\"") || initial.Contains("\"key\"") || initial.Contains("invoke"))
                throw new Exception("Unverified background observation "+data["reason"]);
            dom("document.querySelector('span').textContent='Updated'");
            Task.Delay(140).Wait();
            timer.Restart();
            var latest=observe();
            long second=timer.ElapsedMilliseconds;
            if (!latest.Contains("Updated") || latest.Contains("Pending") || WindowFromPoint(corner)!=overlay)
                throw new Exception("Stale observation or notification changed");
            Action<string> reject = why=>{
                dynamic result=json.DeserializeObject(observe());
                if (result["verified"] || result["rows"].Length!=0 || result["reason"]!=why)
                    throw new Exception("Expected "+why+", got "+result["reason"]);
            };
            step.text="private-";reject("no_visible_match");
            step.text="Item";step.expect="Second view";reject("landmark_not_unique_or_missing");
            step.expect="Overview";
            dom("document.body.insertAdjacentHTML('beforeend','<b style=position:fixed;top:445px>Overview</b>')");
            Task.Delay(140).Wait();
            reject("landmark_not_unique_or_missing");
            dom("document.body.lastElementChild.remove()");
            Task.Delay(140).Wait();
            var r=((object[])data["rows"][0]["cells"][0]["rect"]).Select(Convert.ToDouble).ToArray();
            form.Invoke(new Action(()=>SetWindowPos(overlay,IntPtr.Zero,(int)r[0]+1,(int)r[1]+1,405,130,0x14)));
            reject("covered");
            Console.WriteLine("PASS observeRows background 405x130 popup, live change {0}/{1}ms, cover, protected and other view refused, no keys",first,second);
        }
        finally { CloseCover(target.Handle,overlay); }
    }

    static void CheckTabs(Form form, WebView2 web, WebView2 behind, IntPtr handle)
    {
        Func<WebView2,string,string> js = (pane,script) => ((Task<string>)form.Invoke(
            new Func<Task<string>>(()=>pane.ExecuteScriptAsync(script)))).Result;
        form.Invoke(new Action(()=>{ behind.Dock=DockStyle.Fill; behind.ZoomFactor=web.ZoomFactor; }));
        const string html = "<section role='dialog' style='display:block;position:fixed;left:51px;top:211px;margin:0;padding:0'>"+
            "<table style='font:16px Arial;border-collapse:collapse'><tr><td style='padding:0'><a href='#' onclick='window.times++;return false'>Open sample</a></td></tr></table>"+
            "</section><p style='position:fixed;top:302px'>API key</p><input type=password value='fixture-data'>";
        foreach (var pane in new[] {web,behind}) js(pane,"window.times=0;document.body.innerHTML="+
            json.Serialize(html+"<b style='position:fixed;top:88px'>"+(pane==web ? "First view" : "Second view")+"</b>"));
        var root = UI.FromHandle(handle);
        // The private form embeds WebView2 out of process. For this lower-level
        // provider test use the embedded browser PID with the fixture's root.
        int pid = root.FindFirst(TreeScope.Descendants,new PropertyCondition(UI.ControlTypeProperty,ControlType.Document)).Current.ProcessId;
        var target = new Desktop.Target { Handle=handle,Owner=pid,Started=Desktop.RequireOwnerStart(pid) };
        Step old=null;
        Rows previous=null;
        string timings="";
        foreach (var pane in new[] {web,behind,web})
        {
            form.Invoke(new Action(pane.BringToFront));
            Task.Delay(280).Wait();
            var clock = Stopwatch.StartNew();
            var page = Rows.CaptureView(target,false);
            string reply = json.Serialize(page.Page(new Step { op="viewRows" }));
            timings += " " + clock.ElapsedMilliseconds;
            if (reply.Contains("API key") || reply.Contains("fixture-data") || reply.Contains("snapshot") || reply.Contains("ND ") ||
                !reply.Contains(pane==web ? "First view" : "Second view") || reply.Contains(pane==web ? "Second view" : "First view"))
                throw new Exception("Incorrect view, privacy or cached data");
            dynamic data=json.DeserializeObject(json.Serialize(page.Page(new Step{text="Open sample"})));
            if (data["total"]!=1 || !data["verified"]) throw new Exception("Missing current row");
            var row=data["rows"][0];
            var link=((object[])row["cells"]).Cast<dynamic>().Single(c=>c["type"]=="Hyperlink");
            var step=new Step {op="hitInfo",row=row["row"],key=link["key"],name="Open sample"};
            var live=Rows.CaptureView(target,true);
            if (!Rows.ViewStep(step)) throw new Exception("Unscoped token");
            if (old!=null)
            {
                try { previous.CheckView(target);throw new Exception("Renderer change missed"); }
                catch (Vision.PointException ex) { if (ex.Reason!="renderer_changed") throw; }
                try { live.Resolve(old);throw new Exception("Stale link accepted"); }
                catch (InvalidOperationException) { }
            }
            var cell=live.Resolve(step);
            var point=Desktop.Center(cell);
            var hit=Desktop.InspectPoint(root,pid,live,step,c=>UI.FromPoint(new System.Windows.Point(point.X,point.Y)),target);
            if (!hit.pointMatched || hit.anchorRenderer!="renderer_hit" || hit.row!=step.row || hit.key!=step.key)
                throw new Exception("Unbound fixture link " + json.Serialize(hit));
            if (pane==behind)
            {
                live.CheckView(target);
                cell.Invoke();
                Task.Delay(190).Wait();
            }
            previous=live;old=step;
        }
        js(web,"document.querySelector('a').outerHTML=document.querySelector('a').outerHTML");
        Task.Delay(200).Wait();
        try { Rows.CaptureView(target,true).Resolve(old);throw new Exception("Replaced link accepted"); }
        catch (Vision.PointException) { throw; }
        catch (InvalidOperationException) { }
        CheckViewRecovery(form,web,behind,target,root);
        CheckObservation(form,target,script=>js(web,script));
        if (js(web,"window.times")!="0" || js(behind,"window.times")!="1") throw new Exception("Wrong page or repeated link");
        Console.WriteLine("PASS viewRows A/B/A ms{0}, stale refused, click 0/1",timings);
        form.Invoke(new Action(()=>web.Focus()));
        var front=root.FindFirst(TreeScope.Descendants,new PropertyCondition(UI.NameProperty,"ND isolated draft"));
        CheckTabStops(handle,front,pid,script=>js(web,script));
    }
#endif

    // On an inactive private desktop simulate the foreground and idle samples
    // only. Use actual window styles, identities, native command and geometry.
    static void CheckMaximize(IntPtr handle)
    {
        int pid = Process.GetCurrentProcess().Id;
        var target = new Desktop.Target { Handle=handle, Owner=pid, Started=Desktop.RequireOwnerStart(pid) };
        int calls=0;
        Func<Desktop.WindowState> sample = () => new Desktop.WindowState { front=handle, foreground=true,
            unlocked=true, minimized=false, maximized=Desktop.IsZoomed(handle), requiredIdleSeconds=60,
            idleSeconds=60, inputHeld=false, last=77 };
        foreach (string kind in new[]{"takeover","locked","held","recent","background","stale"})
        {
            calls=0;
            if (kind=="stale") target.Started++;
            dynamic stop=json.DeserializeObject(json.Serialize(Desktop.Maximize(target,()=>{
                var state=sample();
                if (++calls==2) switch (kind)
                {
                    case "takeover": state.last++; break;
                    case "locked": state.unlocked=false; state.reason="locked"; break;
                    case "held": state.inputHeld=true; break;
                    case "recent": state.idleSeconds=59; break;
                    case "background": state.foreground=false; break;
                }
                return state;
            })));
            if (kind=="stale") target.Started--;
            if (stop["count"]!=0 || stop["verified"] || Desktop.IsZoomed(handle)) throw new Exception("Unexpected resize "+kind);
        }
        var before=Vision.Geometry(handle).client;
        var first=json.Serialize(Desktop.Maximize(target,sample));
        var after=Vision.Geometry(handle).client;
        dynamic result=json.DeserializeObject(first);
        dynamic again=json.DeserializeObject(json.Serialize(Desktop.Maximize(target,sample)));
        if (!result["verified"] || !result["maximized"] || result["count"]!=1 || before.SequenceEqual(after) ||
            json.Serialize(result["beforeClient"])!=json.Serialize(before) || json.Serialize(result["afterClient"])!=json.Serialize(after) ||
            !again["verified"] || again["count"]!=0 || again["reason"]!="already_maximized") throw new Exception(first);
        Console.WriteLine("PASS maximize {0} -> {1}, 6 refusals, already maximized",json.Serialize(before),json.Serialize(after));
    }

    [STAThread] static int Main(string[] args)
    {
        bool child = args.Length == 3 && (args[0] == "--picker" || args[0] == "--surface");
        if (!child && (args.Length != 2 || args[0] != "--fixture")) return Launch();
        var desktop = GetThreadDesktop(GetCurrentThreadId());
        var name = new StringBuilder(128);
        int size;
        if (!GetUserObjectInformation(desktop, 2, name, 256, out size) || name.ToString() != args[1] || !args[1].StartsWith("NDWeb-")) return 5;
        if (child)
        {
            if (args[0] == "--surface") { Desktop.Initialize(); return SurfaceChild(args[1]); }
            if (!Path.GetFullPath(args[2]).StartsWith(Path.Combine(Path.GetTempPath(), "Picker-"), StringComparison.OrdinalIgnoreCase)) return 7;
            using (var timeout = new System.Threading.Timer(_ => Environment.Exit(8), null, 11000, -1))
            {
                Desktop.Initialize();
                var popup = LayeredFixture();
                try { return FileDialogFixture.Show(IntPtr.Zero, args[2]); }
                finally { DestroyWindow(popup); }
            }
        }
        Desktop.Initialize();
        // Use the same physical coordinates for the test window, UIA and IA2.
        Console.SetOut(new StreamWriter(Console.OpenStandardOutput(), new UTF8Encoding(false)) { AutoFlush = true });
        string profile = Path.Combine(Path.GetTempPath(), args[1]);
        if (String.Equals(Path.GetPathRoot(profile), @"C:\", StringComparison.OrdinalIgnoreCase)) return 7;
        Directory.CreateDirectory(profile);
        foreach (var key in new[] { "LOCALAPPDATA", "APPDATA", "USERPROFILE", "TEMP", "TMP", "TMPDIR" }) Environment.SetEnvironmentVariable(key, profile);
        int failed = 1;
        // Whole integration suite, including dense masks and view detach/restore.
        using (var timeout = new System.Threading.Timer(_ => Environment.Exit(6), null, 110000, -1))
        using (var form = new Form { StartPosition = FormStartPosition.Manual, Left = 10, Top = 10, Width = 1200, Height = 940, ShowInTaskbar = false })
        {
            var web = new WebView2 { Dock = DockStyle.Fill };
            form.Controls.Add(web);
            form.Shown += async (sender, ev) => {
                try
                {
#if !LOCAL_DESKTOP
                    CheckNativeFocus(form);
#endif
                    var env = await CoreWebView2Environment.CreateAsync(null, profile, new CoreWebView2EnvironmentOptions("--force-renderer-accessibility=complete"));
                    await web.EnsureCoreWebView2Async(env);
                    // Keep the CSS fixture inside the private desktop at high host DPI.
                    using (var g = web.CreateGraphics()) web.ZoomFactor = Math.Min(1, 96.0 / g.DpiX);
                    Action restoreOverlap = null;
#if !LOCAL_DESKTOP
                    var behind = new WebView2 { Width=form.ClientSize.Width, Height=form.ClientSize.Height-180 };
                    restoreOverlap = () => form.Invoke(new Action(() => behind.Dock = DockStyle.Fill));
                    form.Controls.Add(behind);
                    behind.SendToBack();
                    await behind.EnsureCoreWebView2Async(env);
                    behind.NavigateToString("<title>ND other view</title><div contenteditable>写一段话</div><table><tr><th>Column</th></tr><tr><td>Test cell</td></tr></table>");
                    web.BringToFront();
                    web.Focus();
#endif
                    Console.WriteLine("WebView2 {0}, test zoom {1:F2}", env.BrowserVersionString, web.ZoomFactor);
                    web.NavigationCompleted += (s, e) => {
                        if (!e.IsSuccess) { form.Close(); return; }
                        var handle = form.Handle;
                        new Thread(() => {
                            try
                            {
                                if (!SetThreadDesktop(desktop)) throw new Exception("Cannot isolate UIA");
                                Desktop.Initialize();
#if !LOCAL_DESKTOP
                                FileDialogFixture.Run(form, handle, args[1], false);
                                FileDialogFixture.Run(form, handle, args[1], true);
                                CheckSurface(form,args[1]);
#endif
                                Run(handle, js => ((Task<string>)form.Invoke(new Func<Task<string>>(() => web.ExecuteScriptAsync(js)))).Result,restoreOverlap);
#if !LOCAL_DESKTOP
                                CheckTabs(form,web,behind,handle);
#endif
                                CheckMaximize(handle);
                                failed = 0;
                            }
                            catch (Exception err) { Console.WriteLine(err); }
                            finally { form.BeginInvoke(new Action(form.Close)); }
                        }).Start();
                    };
                    web.NavigateToString(Html);
                }
                catch (Exception err) { Console.WriteLine(err); form.Close(); }
            };
            Application.Run(form);
        }
        return failed;
    }
}
