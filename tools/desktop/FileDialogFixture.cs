// Real Windows file picker, only in the WebView2 test process on its private desktop.
using System;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Threading.Tasks;
using System.Web.Script.Serialization;
using System.Windows.Forms;

internal static class FileDialogFixture
{
    [ComImport, Guid("DC1C5A9C-E88A-4DDE-A5A1-60F82A20AEF7")] class Picker { }
    [ComImport, Guid("42F85136-DB7E-439C-85F1-E4075D135FC8"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface Dialog
    {
        [PreserveSig] int Show(IntPtr owner);
        void SetFileTypes(uint count, IntPtr list); void SetFileTypeIndex(uint i); void GetFileTypeIndex(out uint i);
        void Advise(IntPtr sink, out uint cookie); void Unadvise(uint cookie);
        void SetOptions(uint flags); void GetOptions(out uint flags);
        void SetDefaultFolder(IntPtr dir); void SetFolder(IntPtr dir); void GetFolder(out IntPtr dir);
        void GetCurrentSelection(out IntPtr item); void SetFileName([MarshalAs(UnmanagedType.LPWStr)] string name);
        void GetFileName(out IntPtr name); void SetTitle([MarshalAs(UnmanagedType.LPWStr)] string title);
        void SetOkButtonLabel(IntPtr text); void SetFileNameLabel(IntPtr text); void GetResult(out ShellItem item);
        void AddPlace(IntPtr item, int pos); void SetDefaultExtension(IntPtr text); void Close(int code);
        void SetClientGuid(ref Guid guid);
    }
    [ComImport, Guid("43826D1E-E718-42EE-BC55-A1E261C37BFE"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface ShellItem
    {
        void BindToHandler(IntPtr context, ref Guid handler, ref Guid iid, out IntPtr result);
        void GetParent(out IntPtr item);
        void GetDisplayName(uint format, [MarshalAs(UnmanagedType.LPWStr)] out string name);
    }
    [DllImport("shell32.dll", CharSet=CharSet.Unicode, PreserveSig=false)]
    static extern void SHCreateItemFromParsingName(string path, IntPtr context, ref Guid iid, out IntPtr item);
    [DllImport("user32.dll")] static extern IntPtr GetWindow(IntPtr window, int what);
    [DllImport("user32.dll")] static extern bool EnumWindows(Desktop.Visit visit, IntPtr l);
    [DllImport("user32.dll")] static extern bool PostMessage(IntPtr window, int msg, IntPtr w, IntPtr l);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetClassName(IntPtr window, StringBuilder name, int len);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr window);
    static string Class(IntPtr h)
    {
        var name = new StringBuilder(128);
        GetClassName(h, name, 128);
        return name.ToString();
    }
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out int pid);
    internal static int Show(IntPtr owner, string path)
    {
        string dir = Path.GetDirectoryName(path);
        var picker = (Dialog)new Picker();
        IntPtr folder;
        var guid = Guid.NewGuid();
        var iid = new Guid("43826D1E-E718-42EE-BC55-A1E261C37BFE");
        SHCreateItemFromParsingName(dir, IntPtr.Zero, ref iid, out folder);
        try
        {
            picker.SetClientGuid(ref guid);
            // No MRU, shortcuts or pinned places. Set the folder explicitly, never use a user's last path.
            picker.SetOptions(0x02000000 | 0x00100000 | 0x00020000 | 0x00040000 | 0x1800 | 0x40 | 8);
            picker.SetFolder(folder);
            int code = picker.Show(owner);
            if (code == 0)
            {
                ShellItem item;
                string name;
                picker.GetResult(out item);
                try { item.GetDisplayName(0x80058000, out name); } // SIGDN_FILESYSPATH
                finally { Marshal.FinalReleaseComObject(item); }
                if (name != path) throw new Exception("Picker result differs from the exact test path");
            }
            return code;
        }
        finally { Marshal.Release(folder); Marshal.FinalReleaseComObject(picker); }
    }

    internal static void Run(Form form, IntPtr owner, string desktop, bool child)
    {
        var dir = Path.Combine(Path.GetTempPath(), "Picker-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(dir);
        var testPath = Path.Combine(dir, child ? "示例 文档 A+B.zip" : "Report 2026.csv");
        var bytes = new byte[22];
        bytes[0] = 80; bytes[1] = 75; bytes[2] = 5; bytes[3] = 6;
        if (child) File.WriteAllBytes(testPath, bytes);
        else File.WriteAllText(testPath, "a,b\n1,2");
        var done = new TaskCompletionSource<int>();
        var process = Process.GetCurrentProcess();
        int pid = process.Id;
        if (child) pid = WebDraftFixture.StartChild(desktop, testPath, done);
        else form.BeginInvoke(new Action(() => {
            try { done.SetResult(Show(owner, testPath)); }
            catch (Exception err) { done.TrySetException(err); }
        }));
        Task.Delay(1800).Wait();
        if (done.Task.IsCompleted) throw new Exception("Unexpected picker result " + done.Task.Result);
        IntPtr dialog = IntPtr.Zero, layer = IntPtr.Zero;
        EnumWindows((h, unused) => {
            int p;
            GetWindowThreadProcessId(h, out p);
            if (child && p == pid && Class(h) == "Static" && IsWindowVisible(h)) layer = h;
            if (p == pid && Class(h) == "#32770" && IsWindowVisible(h)) dialog = h;
            return true;
        }, IntPtr.Zero);
        if (dialog == IntPtr.Zero) throw new Exception("No test picker");
        try
        {
            var parent = new Desktop.Target { Handle = owner, Owner = process.Id, Started = process.StartTime.ToFileTimeUtc() };
            var candidate = new Desktop.Target { Handle = dialog, Owner = pid, Started = Desktop.RequireOwnerStart(pid) };
            var association = Desktop.PickerInfo(parent, candidate);
            if (!association.standardOpen || !association.writableEdit || !association.sameSession || !association.sameImage ||
                (child ? association.dialogChildOfMain != true || !association.childBinding || association.sameProcess :
                    !association.directOwner || !association.sameProcess))
                throw new Exception("Picker association: " + new JavaScriptSerializer().Serialize(association));
            if (child)
            {
                var evidence = Desktop.CropProcessInfo(parent, pid);
                var stale = new Desktop.Target { Handle = owner, Owner = process.Id, Started = parent.Started + 1 };
                if (!evidence.DirectChild || evidence.Started != candidate.Started ||
                    Desktop.CropProcessInfo(stale, pid).DirectChild || Desktop.CropProcessInfo(candidate, process.Id).DirectChild ||
                    Desktop.CropProcessInfo(parent, process.Id).DirectChild)
                    throw new Exception("Unexpected isolated child process relation");
                Console.WriteLine("PASS cropInfo same-image child process, stale parent, reverse and self rejected");
                var active = Vision.Geometry(dialog);
                var center = new System.Drawing.Point(active.client[0] + active.client[2] / 2, active.client[1] + active.client[3] / 2);
                if (Vision.PointOwner(owner,center) != "other_top_process" ||
                    Vision.Cover(owner,new System.Drawing.Rectangle(center.X,center.Y,1,1)) != "other_top_process")
                    throw new Exception("Missing child-process overlay");
                var inside = new System.Drawing.Rectangle(center.X-12,center.Y-8,24,16);
                var children = Desktop.CropChildInfo(parent, inside);
                if (children.d3dCandidate || children.SameSurface(children))
                    throw new Exception("Same-image covering popup mistaken for a D3D child");
                var hits = new System.Collections.Generic.List<Vision.Obstruction>();
                if (Vision.Cover(owner,inside,hits) != null || hits.Count != 1 || hits[0].Box != inside ||
                    hits[0].relation != "other_top_process" ||
                    Vision.CheckVisibleParts(owner,Vision.Uncovered(inside,new[] { hits[0].Box })) != "fully_covered")
                    throw new Exception("Missing cross-process exclusion");
                Console.WriteLine("PASS other process, clipped intersection, covered crop and point blocked");
                WebDraftFixture.CheckCrossProcessLayer(layer);
                var other = (Form)form.Invoke(new Func<Form>(() => { var x = new Form { ShowInTaskbar = false }; x.Show(); return x; }));
                try { if (Desktop.PickerInfo(parent, candidate).Matches) throw new Exception("Ambiguous parent accepted"); }
                finally { form.Invoke(new Action(other.Close)); }
            }
            var picker = Desktop.IdentifyPicker(parent, candidate);
            using (var hash = System.Security.Cryptography.SHA256.Create())
                picker.Digest = BitConverter.ToString(hash.ComputeHash(File.ReadAllBytes(testPath))).Replace("-", "");
            var json = new JavaScriptSerializer();
            Action guard = () => Desktop.CheckPicker(parent, picker);
            Rows receipt;
            var inspect = new Step { op = "fileDialog" };
            dynamic info = json.DeserializeObject(json.Serialize(Desktop.PickerAction(picker, inspect, guard, out receipt, parent.Token)));
            if (!info["empty"] || info["type"] != "Edit" || info["id"] != "1148") throw new Exception("Wrong Edit");
            var fill = new Step { op = "fileName", text = testPath, expect = "" };
            dynamic result = json.DeserializeObject(json.Serialize(Desktop.PickerAction(picker, fill, guard, out receipt, parent.Token)));
            if (!result["verified"] || !result["digestVerified"] || !result["nativeMatched"] || result["value"] != testPath || result["opened"] || done.Task.IsCompleted) throw new Exception("Wrong filename");
            if (Desktop.FileMatches(picker, new string('0', 64))) throw new Exception("Mismatched digest accepted");
            var verify = new Step { op = "fileDialog", expect = testPath };
            var confirm = new Step { op = "confirmFile", expect = testPath, snapshot = result["snapshot"] };
            Action<Action> reject = action => {
                try { action(); } catch (InvalidOperationException) { return; }
                throw new Exception("Unexpected picker acceptance");
            };
            Rows spare;
            reject(() => Desktop.PickerAction(picker, fill, guard, out spare, parent.Token));
            reject(() => receipt.TakeFile(parent.Token, picker.Window.Token + "0", confirm));
            reject(() => receipt.TakeFile(parent.Token, picker.Window.Token, confirm));
            result = json.DeserializeObject(json.Serialize(Desktop.PickerAction(picker, verify, guard, out receipt, parent.Token)));
            confirm.snapshot = result["snapshot"];
            var held = receipt.TakeFile(parent.Token, picker.Window.Token, confirm);
            reject(() => receipt.TakeFile(parent.Token, picker.Window.Token, confirm));
            Console.WriteLine("PASS {0} picker 1148 Edit, occupied/wrong/reused rejected", child ? "child" : "owned");
            Desktop.PickerAction(held, confirm, guard, out spare, parent.Token);
            if (!done.Task.Wait(3000) || done.Task.Result != 0) throw new Exception("Picker confirmation not received");
            Console.WriteLine("PASS IDOK, exact " + Path.GetExtension(testPath) + " result");
        }
        finally { if (!done.Task.IsCompleted && IsWindowVisible(dialog) && GetWindow(dialog, 4) == (child ? IntPtr.Zero : owner))
            PostMessage(dialog, 0x10, IntPtr.Zero, IntPtr.Zero); }
    }
}
