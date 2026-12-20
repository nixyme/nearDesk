// One JSON line in, one reply out. Only the remote build needs an SSH bridge.
using System;
using System.Diagnostics;
using System.IO;
using System.IO.Pipes;
using System.Runtime.InteropServices;
using System.Security.AccessControl;
using System.Security.Cryptography;
using System.Security.Principal;
using System.Text;
using System.Text.RegularExpressions;
using System.Web.Script.Serialization;

internal static partial class Session
{
    static readonly UTF8Encoding Utf8 = new UTF8Encoding(false, true);
    static readonly JavaScriptSerializer Json = new JavaScriptSerializer { MaxJsonLength = 2097152, RecursionLimit = 12 };
    const int DefaultMs = 15000;
    const int IdleMs = 60000;

    // A modal Electron tree can exceed the ordinary command budget on its own.
    // Adjacent row reads share one traversal. Mutations always need a fresh tree.
    internal static int BudgetMs(Request request)
    {
        int scans = 0;
        bool previousRead = false;
        if (request != null && request.steps != null)
        foreach (var step in request.steps)
        {
            if (step == null) continue;
            if (step.op == "refreshRows" || step.op == "draft" || step.op == "focusDraft" || step.op == "draftPrefix" || step.op == "continueDraft" ||
                step.op == "editorInfo" || step.op == "hitInfo" ||
                step.op == "verifyFile" || request.sha256 != null || step.op == "confirmFile" ||
                step.op == "imageInfo" || step.op == "clickImage" ||
                step.op == "regionText" || step.op == "clickRegionText" || step.op == "waitNotice") return 90000;
            if (step.op == "crop" || step.op == "cropVisible" || step.op == "preview") return 45000; // two protection scans and OCR
            if (step.op == "hover") return 93000; // two scans and bounded menu animation
            if (step.op == "waitChanges")
                return 90000 + Math.Min(Rows.MaxWaitMs, Math.Max(0, step.waitMs ?? Rows.DefaultWaitMs));
            if (step.op == "status" && request.steps.Length == 1)
                return DefaultMs + Math.Min(Rows.MaxWaitMs, Math.Max(0, step.waitMs ?? 0));
            if ((step.op == "viewRows" || step.op == "observeRows") && request.steps.Length == 1)
                return 45000 + Math.Min(Rows.MaxWaitMs, Math.Max(0, step.waitMs ?? 0));
            bool read = step.op == "rows" || step.op == "viewRows" || (step.op == "read" && step.row != null);
            if (read ? !previousRead && step.snapshot == null : step.op == "inspect" || step.op == "focus" || step.op == "fileRows" || step.row != null)
                scans++;
            previousRead = read;
        }
        return scans == 0 ? DefaultMs : Math.Min(90000, scans * 45000);
    }

    [DllImport("kernel32.dll")] internal static extern uint WTSGetActiveConsoleSessionId();
    [DllImport("kernel32.dll")] static extern IntPtr GetStdHandle(int stream);
#if !LOCAL_DESKTOP
    static readonly string Exe = Process.GetCurrentProcess().MainModule.FileName;
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool GetNamedPipeClientProcessId(IntPtr pipe, out uint pid);

    static string Digest()
    {
        using (var file = File.OpenRead(Exe))
        using (var hash = SHA256.Create())
            return BitConverter.ToString(hash.ComputeHash(file)).Replace("-", "").ToLowerInvariant();
    }

    // The session launcher has no triggers, password, elevation, or network listener.
    // Remove its registration as soon as the interactive worker connects.
    static void Launch(NamedPipeServerStream pipe, string name, SecurityIdentifier user, string runtime)
    {
        dynamic scheduler = Activator.CreateInstance(Type.GetTypeFromProgID("Schedule.Service"));
        scheduler.Connect();
        dynamic folder = scheduler.GetFolder(@"\");
        dynamic task = scheduler.NewTask(0);
        task.Principal.UserId = user.Value;
        task.Principal.LogonType = 3; // TASK_LOGON_INTERACTIVE_TOKEN
        task.Principal.RunLevel = 0;
        task.Settings.DisallowStartIfOnBatteries = false;
        task.Settings.StopIfGoingOnBatteries = false;
        task.Settings.ExecutionTimeLimit = "PT5M";
        task.Settings.AllowDemandStart = true;
        dynamic action = task.Actions.Create(0);
        action.Path = Exe;
        action.Arguments = "--desktop " + name + " " + runtime;
        dynamic registered = folder.RegisterTaskDefinition(name, task, 2, user.Value, null, 3, null);
        try
        {
            var connect = pipe.BeginWaitForConnection(null, null);
            registered.RunEx(null, 4, (int)WTSGetActiveConsoleSessionId(), null);
            if (!connect.AsyncWaitHandle.WaitOne(DefaultMs)) throw new TimeoutException("No interactive user session.");
            pipe.EndWaitForConnection(connect);
            uint pid;
            if (!GetNamedPipeClientProcessId(pipe.SafePipeHandle.DangerousGetHandle(), out pid))
                throw new IOException("Cannot verify local desktop worker.");
            using (var worker = Process.GetProcessById((int)pid))
                if (worker.SessionId != WTSGetActiveConsoleSessionId() ||
                    !String.Equals(worker.MainModule.FileName, Exe, StringComparison.OrdinalIgnoreCase))
                    throw new IOException("Wrong desktop worker.");
        }
        finally { folder.DeleteTask(name, 0); }
    }

    static int Bridge(string host, string digest, string runtime)
    {
        if (!String.Equals(host, Environment.MachineName, StringComparison.OrdinalIgnoreCase) || digest != Digest() ||
            !Regex.IsMatch(runtime, @"\A[0-9a-f]{64}\z"))
            throw new InvalidOperationException("Host or desktop tool version mismatch.");
        // Read the redirected SSH pipe directly. Console.ReadLine can stall after a reply.
        var input = new Microsoft.Win32.SafeHandles.SafeFileHandle(GetStdHandle(-10), false);
        var sid = WindowsIdentity.GetCurrent().User;
        string name = "NearDesk-Desktop-" + Guid.NewGuid().ToString("N");
        var rules = new PipeSecurity();
        rules.SetAccessRuleProtection(true, false);
        rules.AddAccessRule(new PipeAccessRule(new SecurityIdentifier(WellKnownSidType.NetworkSid, null),
            PipeAccessRights.FullControl, AccessControlType.Deny));
        rules.AddAccessRule(new PipeAccessRule(sid, PipeAccessRights.ReadWrite, AccessControlType.Allow));
        using (var stdin = new StreamReader(new FileStream(input, FileAccess.Read, 4096, false), Utf8))
        using (var pipe = new NamedPipeServerStream(name, PipeDirection.InOut, 1, PipeTransmissionMode.Byte,
            PipeOptions.Asynchronous, 4096, 4096, rules))
        {
            var line = stdin.ReadLineAsync();
            if (!line.Wait(IdleMs) || line.Result == null) return 0;
            Launch(pipe, name, sid, runtime);
            var reader = new StreamReader(pipe, Utf8);
            var writer = new StreamWriter(pipe, Utf8) { AutoFlush = true };
            do
            {
                if (line.Result.Length == 0 || Utf8.GetByteCount(line.Result) > 16384)
                    throw new ArgumentException("Invalid request length.");
                var request = Json.Deserialize<Request>(line.Result);
                int budget = BudgetMs(request);
                writer.WriteLine(line.Result);
                var result = reader.ReadLineAsync();
                if (!result.Wait(budget) || result.Result == null)
                {
                    bool readOnly = request != null && request.open == null && request.steps != null &&
                        Array.TrueForAll(request.steps, s => s != null && (s.op == "rows" || s.op == "viewRows" || s.op == "observeRows" || s.op == "fileRows" || s.op == "refreshRows" || s.op == "waitChanges" || s.op == "inspect" ||
                            s.op == "read" || s.op == "focusInfo" || s.op == "draftPrefix" || s.op == "regionText" || s.op == "waitNotice" || s.op == "verifyFile" || s.op == "editorInfo" || s.op == "hitInfo" ||
                            s.op == "fileDialog" || s.op == "fileDialogInfo" || s.op == "status" || s.op == "crop" || s.op == "cropInfo" ||
                            s.op == "imageInfo" || s.op == "cropVisible" || s.op == "preview" || s.op == "controls" || s.op == "findText"));
                    Console.WriteLine(Json.Serialize(new Reply { error = readOnly
                        ? "UIA read incomplete (timeout or worker closed, budget " + budget / 1000 + "s). No input requested."
                        : "Desktop operation incomplete. Outcome unknown. Do not replay." }));
                    return 2;
                }
                Console.WriteLine(result.Result);
                if (!Json.Deserialize<Reply>(result.Result).ok) return 2;
                line = stdin.ReadLineAsync();
            } while (line.Wait(IdleMs) && line.Result != null);
            return 0;
        }
    }

#endif

    internal static string EncodeReply(Reply reply)
    {
        // Preserve the failure exit and empty results. Never claim no input
        // after the first delivery attempt, even on a timeout or lost reply.
        var progress = reply.Draft;
        if (!reply.ok && progress != null && !progress.Sent)
            return Json.Serialize(new { reply.host, reply.ok, reply.error, reply.results,
                draftRecovery = new { phase=progress.Phase, expanded=progress.Expanded,
                    needsFreshRows=true, written=false, submitted=false } });
        return Json.Serialize(reply);
    }

    internal static string Execute(Request request, OpenSky sky, ref Rows snapshot, out bool ok)
    {
        var reply = new Reply();
        using (var deadline = new System.Threading.Timer(_ => Environment.Exit(3), null, BudgetMs(request) - 500, -1))
        {
            try
            {
                Desktop.Run(request, reply, sky, ref snapshot);
                reply.ok = true;
            }
            catch (Exception e) { reply.error = e.Message; }
            ok = reply.ok;
            return EncodeReply(reply);
        }
    }

    internal static string Execute(Request request, OpenSky sky, ref Rows snapshot)
    {
        bool ok;
        return Execute(request, sky, ref snapshot, out ok);
    }

#if !LOCAL_DESKTOP
    static void Worker(string name, string runtime)
    {
        if (!Regex.IsMatch(name, @"\ANearDesk-Desktop-[a-f0-9]{32}\z")) throw new ArgumentException("Invalid session.");
        using (var sky = new OpenSky(Path.GetDirectoryName(Exe), runtime))
        using (var pipe = new NamedPipeClientStream(".", name, PipeDirection.InOut,
            PipeOptions.Asynchronous, TokenImpersonationLevel.Identification))
        {
            pipe.Connect(5000);
            var reader = new StreamReader(pipe, Utf8);
            var writer = new StreamWriter(pipe, Utf8) { AutoFlush = true };
            Desktop.Initialize();
            Rows snapshot = null;
            while (true)
            {
                var read = reader.ReadLineAsync();
                if (!read.Wait(IdleMs + 1000) || read.Result == null) return;
                writer.WriteLine(Execute(Json.Deserialize<Request>(read.Result), sky, ref snapshot));
            }
        }
    }

    public static int Main(string[] args)
    {
        try
        {
            if (args.Length == 3 && args[0] == "--desktop") { Worker(args[1], args[2]); return 0; }
            // SSH redirects the standard handles. Setting a console code page requires a console.
            Console.SetOut(new StreamWriter(Console.OpenStandardOutput(), Utf8) { AutoFlush = true });
            Console.SetError(new StreamWriter(Console.OpenStandardError(), Utf8) { AutoFlush = true });
            if (args.Length == 4 && args[0] == "--bridge") return Bridge(args[1], args[2], args[3]);
            Console.Error.WriteLine("Use the local NearDesk desktop client.");
            return 1;
        }
        catch (Exception e) { Console.Error.WriteLine(e.Message); return 1; }
    }
#endif
}
