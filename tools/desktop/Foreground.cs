using System;
using System.Collections.Concurrent;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Text;
using System.Threading;
using System.Threading.Tasks;

internal static partial class Desktop
{
    [StructLayout(LayoutKind.Sequential)]
    struct LastInput { public uint size, time; }
    [DllImport("user32.dll")] static extern bool GetLastInputInfo(ref LastInput input);
    [DllImport("user32.dll")] static extern bool IsWindowEnabled(IntPtr window);
    [DllImport("user32.dll")] static extern bool ShowWindow(IntPtr window, int command);
    [DllImport("user32.dll")] internal static extern bool IsZoomed(IntPtr window);
    [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr window);
    [DllImport("wtsapi32.dll", CharSet=CharSet.Unicode)]
    static extern bool WTSQuerySessionInformation(IntPtr server, int session, int info, out IntPtr data, out int size);
    [DllImport("wtsapi32.dll")] static extern void WTSFreeMemory(IntPtr data);

    internal static uint? InputTick()
    {
        var input = new LastInput { size = (uint)Marshal.SizeOf(typeof(LastInput)) };
        return GetLastInputInfo(ref input) ? (uint?)input.time : null;
    }

    internal static uint? ObserveInput(Target target, uint? before, int waitMs = 120)
    {
        var current = InputTick();
        if (!before.HasValue || !current.HasValue || current != before) return current;
        var timer = Stopwatch.StartNew();
        while (timer.ElapsedMilliseconds < waitMs)
        {
            if (target != null && GetForegroundWindow() != target.Handle) break;
            Thread.Sleep(10);
            current = InputTick();
            if (!current.HasValue || current != before) break;
        }
        return current;
    }

    // The console can stay unlocked while its display is off. Read the initial
    // GUID_SESSION_DISPLAY_STATUS notification only, never change power policy.
    static readonly Guid DisplayStatus = new Guid("2b84c20e-ad23-4ddf-93db-05ffbd7efca5");
    delegate uint PowerCallback(IntPtr context, uint kind, IntPtr data);
    [StructLayout(LayoutKind.Sequential)]
    struct Subscription { internal PowerCallback callback; internal IntPtr context; }
    [DllImport("powrprof.dll")] static extern uint PowerSettingRegisterNotification(ref Guid guid, uint flags,
        ref Subscription subscription, out IntPtr handle);
    [DllImport("powrprof.dll")] static extern uint PowerSettingUnregisterNotification(IntPtr handle);
    static readonly PowerCallback DisplayCallback = OnDisplay;
    static long displayQuery;
    // A late callback must never complete a newer query or access a freed handle.
    static readonly ConcurrentDictionary<IntPtr,TaskCompletionSource<int>> displayRequests =
        new ConcurrentDictionary<IntPtr,TaskCompletionSource<int>>();

    static uint OnDisplay(IntPtr context, uint kind, IntPtr data)
    {
        TaskCompletionSource<int> result;
        if (kind == 0x8013 && data != IntPtr.Zero && displayRequests.TryGetValue(context,out result) &&
            Marshal.ReadInt32(data,16) == 4 && (Guid)Marshal.PtrToStructure(data,typeof(Guid)) == DisplayStatus)
            result.TrySetResult(Marshal.ReadInt32(data,20));
        return 0;
    }

    internal static string SessionDisplay()
    {
        var setting = DisplayStatus;
        var id = new IntPtr(Interlocked.Increment(ref displayQuery));
        var request = new Subscription { callback=DisplayCallback, context=id };
        var reply = new TaskCompletionSource<int>();
        displayRequests[id] = reply;
        try
        {
            IntPtr handle;
            if (PowerSettingRegisterNotification(ref setting,2,ref request,out handle) != 0) return "unknown";
            try
            {
                if (!reply.Task.Wait(150)) return "unknown";
                switch (reply.Task.Result) { case 0: return "off"; case 1: return "on"; case 2: return "dim"; }
                return "unknown";
            }
            finally { PowerSettingUnregisterNotification(handle); }
        }
        catch (EntryPointNotFoundException) { return "unknown"; }
        catch (DllNotFoundException) { return "unknown"; }
        finally { displayRequests.TryRemove(id,out reply); }
    }

    // LASTINPUTINFO has no source, device or sequence number. Only correlate
    // successful requests on this connection. No tick ever grants permission.
    internal sealed class InputObservation
    {
        readonly uint? before, after;
        readonly string operation;
        readonly bool? foreground;
        internal InputObservation(string op, uint? start, uint? end)
            : this(op, start, end, null) { }

        internal InputObservation(string op, uint? start, uint? end, bool? targetForeground)
        { operation = op; before = start; after = end; foreground = targetForeground; }

        internal string Relation(uint? current)
        {
            if (!current.HasValue || !before.HasValue || !after.HasValue) return "unknown";
            if (current != after) return "changed_since_action";
            return before == after ? "no_change_observed" : "changed_during_action";
        }

        internal string Delivery(uint? current)
        {
            if (foreground == false) return "foreground_changed";
            if (!current.HasValue || !before.HasValue || !after.HasValue) return "unknown";
            if (before != after) return "local_input_observed";
            return "local_input_not_observed";
        }

        internal object Describe(uint? current)
        {
            return new { operation, relation = Relation(current), delivery = Delivery(current),
                source = "GetLastInputInfo", foreground };
        }
    }

    // x64 WTSINFOEXW has an 8-byte aligned Level1 union. Only read its first three fields.
    static bool? Unlocked()
    {
        IntPtr data;
        int size;
        if (!WTSQuerySessionInformation(IntPtr.Zero, SessionId, 25, out data, out size)) return null;
        try
        {
            if (size < 20 || Marshal.ReadInt32(data) != 1 || Marshal.ReadInt32(data, 8) != SessionId ||
                Marshal.ReadInt32(data, 12) != 0) return null; // WTSActive
            int flags = Marshal.ReadInt32(data, 16);
            if (flags != 0 && flags != 1) return null;
            return flags == 1;
        }
        finally { WTSFreeMemory(data); }
    }

    internal sealed class WindowState
    {
        public bool? unlocked, foreground, minimized, maximized;
        public int? idleSeconds;
        public int? idleRemainingSeconds;
        public bool? inputHeld;
        public object inputObservation;
        public int requiredIdleSeconds;
        public bool activated;
        public string reason;
        public object activationRecovery;
        public Vision.Frame display;
        public RendererView view;
        // Never serialize the other application's handle or the input tick.
        internal IntPtr front;
        internal uint last;
        internal bool enabled;

        internal WindowState Result(string value)
        {
            reason = value;
            return this;
        }

        internal WindowState Evaluate(bool enabled, bool held)
        {
            this.enabled = enabled;
            inputHeld = held;
            if (idleSeconds.HasValue) idleRemainingSeconds = Math.Max(0,requiredIdleSeconds - idleSeconds.Value);
            if (foreground == true && minimized == false) return Result("already_foreground");
            if (!idleSeconds.HasValue) return Result("idle_unknown");
            if (held || idleSeconds < requiredIdleSeconds) return Result("user_active");
            if (front == IntPtr.Zero) return Result("foreground_unavailable");
            if (!enabled) return Result("window_disabled");
            return Result("ready");
        }
    }

    static WindowState Sample(Target target, int seconds)
    {
        var state = new WindowState { requiredIdleSeconds = seconds, unlocked = Unlocked() };
        if (state.unlocked != true)
            return state.Result(state.unlocked == false ? "locked" : "desktop_unavailable");
        try
        {
            target.Check(true);
        }
        catch (OperationCanceledException) { return state.Result("user_active"); }
        catch (InvalidOperationException) { return state.Result("window_or_desktop_changed"); }
        catch (ArgumentException) { return state.Result("window_changed"); }
        state.front = GetForegroundWindow();
        state.foreground = state.front == target.Handle;
        state.minimized = IsIconic(target.Handle);
        state.maximized = IsZoomed(target.Handle);
        bool enabled = IsWindowEnabled(target.Handle);
        var tick = InputTick();
        if (tick.HasValue)
        {
            uint elapsed = unchecked((uint)Environment.TickCount - tick.Value);
            if (elapsed <= Int32.MaxValue) state.idleSeconds = (int)(elapsed / 1000);
            state.last = tick.Value;
        }
        return state.Evaluate(enabled, InputHeld());
    }

    // Observation never requests the foreground. Bind the input sample and the
    // foreground owner for the duration of the read without exposing either.
    internal static void CheckObservation(WindowState state, WindowState start)
    {
        if (state.unlocked != true || !state.foreground.HasValue || state.minimized != false || !state.enabled ||
            state.front == IntPtr.Zero || !state.idleSeconds.HasValue || state.inputHeld != false)
            throw new Vision.PointException("window_not_ready","view");
        if (state.front != start.front || state.foreground != start.foreground)
            throw new Vision.PointException("foreground_changed","view");
        if (state.last != start.last) throw new Vision.PointException("input_changed","view");
    }

    static readonly int[] MouseAndModifiers = { 1, 2, 4, 5, 6, 16, 17, 18, 27, 91, 92 };

    internal static bool InputHeld()
    {
        foreach (int key in MouseAndModifiers)
            if (GetAsyncKeyState(key) < 0) return true;
        return false;
    }

#if !LOCAL_DESKTOP
    // Only a fixed, pre-verified Authenticode build. No command line, PATH,
    // shortcut, browser URL or caller-supplied executable. Pin the whole signed
    // file as well as the publisher, and deny writes until CreateProcess returns.
    internal const string InstalledApp = "jlc-assistant";
    const string AppSha = "EBFA64CD70F338991D84554E503F0E85D5B60DF1D1F33C07060959A911679006";
    const string AppSigner = "554242183AF9D1A827CEB5E139843622DC22761D";

    internal static FileStream PinnedFile(string path, string digest, string signer)
    {
        CheckLocalPath(path);
        var file = new FileStream(path,FileMode.Open,FileAccess.Read,FileShare.Read,65536,FileOptions.SequentialScan);
        try
        {
            using (var sha = SHA256.Create())
                if (BitConverter.ToString(sha.ComputeHash(file)).Replace("-","") != digest) throw new InvalidOperationException();
            using (var signed = X509Certificate.CreateFromSignedFile(path))
                if (signed.GetCertHashString() != signer) throw new InvalidOperationException();
            CheckLocalPath(path);
            return file;
        }
        catch { file.Dispose(); throw; }
    }

    internal static bool LaunchReady(uint? first, uint? now, uint clock, bool unlocked, bool held, IntPtr front, IntPtr current)
    {
        if (!unlocked || held || !first.HasValue || now != first || front == IntPtr.Zero || front != current) return false;
        uint elapsed = unchecked(clock - now.Value);
        return elapsed >= 60000 && elapsed <= Int32.MaxValue;
    }

    static object OpenInstalled()
    {
        var path = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles),
            "SZJLC",InstalledApp,InstalledApp + ".exe");
        var tick = InputTick();
        var front = GetForegroundWindow();
        Action guard = () => {
            CheckDesktop();
            bool unlocked = Unlocked()==true;
            if (!LaunchReady(tick,InputTick(),unchecked((uint)Environment.TickCount),unlocked,InputHeld(),front,GetForegroundWindow()))
                throw new InvalidOperationException("Open requires an unchanged, unlocked desktop and 60s idle.");
        };
        guard();
        FileStream image;
        try { image = PinnedFile(path,AppSha,AppSigner); }
        catch (Exception) { throw new InvalidOperationException("Installed build or publisher unverified. No launch."); }
        using (image)
        using (var gate = new System.Threading.Mutex(false,@"Local\NearDesk.Open." + InstalledApp))
        {
            if (!gate.WaitOne(0)) throw new InvalidOperationException("Launch already in progress. Do not replay.");
            try
            {
                var running = Process.GetProcessesByName(InstalledApp);
                try
                {
                    var windows = Find(InstalledApp,true).Count;
                    if (running.Length != 0 || windows != 0)
                        return new { count=0, verified=false, reason="already_running", discoverableWindows=windows };
                }
                finally { foreach (var process in running) process.Dispose(); }
                guard();
                try
                {
                    using (var child = Process.Start(new ProcessStartInfo(path) {
                        UseShellExecute=false, WorkingDirectory=Path.GetDirectoryName(path), CreateNoWindow=true }))
                    {
                        var resolved = new StringBuilder(1024);
                        var started = OwnerStart(child.Id,InstalledApp+".exe",resolved);
                        if (started <= 0 || !path.Equals(resolved.ToString(),StringComparison.OrdinalIgnoreCase))
                            throw new InvalidOperationException();
                        child.WaitForInputIdle(6000);
                        CheckDesktop();
                        var current = GetForegroundWindow();
                        bool verified = !child.HasExited && current != IntPtr.Zero && Pid(current)==child.Id &&
                            OwnerStart(child.Id)==started && Unlocked()==true && !InputHeld() && InputTick()==tick &&
                            IsWindowVisible(current) && !IsIconic(current) && GetForegroundWindow()==current;
                        return new { sent="open", via="NearDesk", count=1, verified, reason=verified ? "foreground_confirmed" : "check_status" };
                    }
                }
                catch (Exception) { throw new InvalidOperationException("Launch unconfirmed. Check status. Do not replay."); }
            }
            finally { gate.ReleaseMutex(); }
        }
    }
#endif

    // There is no focus-stealing workaround and no retry. A restore may succeed
    // even if the subsequent foreground request is refused or the user resumes.
    internal static WindowState Activate(Func<WindowState> sample, Action restore, Func<bool> request)
    {
        var first = sample();
        if (first.reason != "ready") return first;
        var now = sample();
        if (now.reason != "ready") return now;
        if (now.front != first.front || now.last != first.last || now.minimized != first.minimized)
            return now.Result("state_changed");
        if (now.minimized == true)
        {
            restore();
            now = sample();
            if (now.reason != "ready") return now;
            if (now.minimized != false) return now.Result("restore_not_confirmed");
            if (now.front != first.front || now.last != first.last) return now.Result("state_changed");
        }
        bool accepted = request();
        now = sample();
        if (!accepted || now.foreground != true || now.minimized != false)
        {
            // The API result and the observed desktop can differ. Keep both.
            // The OS does not report why it refused or when it might allow focus.
            string next = "check_status";
            if (now.reason == "window_changed") next = "rediscover_window";
            else if (now.reason == "locked") next = "wait_for_unlock";
            else if (now.reason == "user_active" || now.inputHeld == true || now.idleRemainingSeconds > 0)
                next = "wait_for_idle";
            else if (!accepted && now.reason == "ready" && now.foreground == false)
                next = "wait_for_foreground";
            now.activationRecovery = new { statusReason = now.reason, restored = first.minimized == true, next, replay = false };
            return now.Result(accepted ? "foreground_not_confirmed" : "foreground_denied");
        }
        now.activated = true;
        return now.Result("activated");
    }

    // A single synchronous system command, never a restore, activation or input
    // gesture. The command return value alone says nothing about the final size.
    internal static object Maximize(Target target, Func<WindowState> sample)
    {
        var h = target.Handle;
        var first = sample();
        Vision.Frame before = null;
        int count = 0;
        Func<WindowState,string,object> finish = (state, reason) => {
            var after = state.unlocked == true && state.foreground == true && state.minimized == false &&
                Pid(h) == target.Owner && OwnerStart(target.Owner) == target.Started ? Vision.Geometry(h).client : null;
            bool verified = reason == null && after != null && state.maximized == true;
            return new { count, verified, state.maximized, state.unlocked, state.foreground, state.minimized,
                state.idleSeconds, state.requiredIdleSeconds, state.inputHeld,
                beforeClient = before == null ? null : before.client, afterClient = after,
                reason = reason ?? (!verified ? "maximize_not_confirmed" : count == 0 ? "already_maximized" : "maximized") };
        };
        Func<WindowState,string> blocked = state => {
            if (state.unlocked != true || !state.foreground.HasValue) return state.reason ?? "window_changed";
            if (state.minimized != false) return "minimized";
            if (state.foreground != true || state.front != h) return "not_foreground";
            if (!state.idleSeconds.HasValue) return "idle_unknown";
            if (state.inputHeld != false || state.idleSeconds < Math.Max(60,state.requiredIdleSeconds)) return "user_active";
            if (state.last != first.last) return "input_changed";
            if (Pid(h) != target.Owner || GetAncestor(h,2) != h || !IsWindowEnabled(h) ||
                target.Started <= 0 || OwnerStart(target.Owner) != target.Started) return "window_unavailable";
            return null;
        };
        string stop = blocked(first);
        if (stop != null) return finish(first,stop);
        before = Vision.Geometry(h);
        if (before.client == null || before.dpi == 0) return finish(first,"geometry_unavailable");
        var now = sample();
        stop = blocked(now);
        if (stop != null) return finish(now,stop);
        if (now.maximized != first.maximized || Vision.Geometry(h).Diff(before) != "stable") return finish(now,"state_changed");
        if (now.maximized == true) return finish(now,null);
        if ((WindowStyle(h,-16) & 0x10000) == 0) return finish(now,"maximize_unsupported"); // WS_MAXIMIZEBOX
        IntPtr result;
        count = 1;
        bool completed = SendMessageTimeout(h,0x112,new IntPtr(0xf030),IntPtr.Zero,0x23,2000,out result) != IntPtr.Zero;
        now = sample();
        return finish(now, completed ? blocked(now) : "outcome_unknown");
    }

    static object WindowOperation(string app, string token, Step step, InputObservation observation)
    {
        int seconds = step.minIdleSeconds ?? 60;
        if (String.IsNullOrWhiteSpace(token) || seconds < 60 || seconds > 86400 ||
            step.id != null || step.name != null || step.control != null || step.row != null ||
            step.key != null || step.type != null || step.snapshot != null || step.text != null ||
            step.expect != null || step.limit != null || step.offset != null ||
            (step.waitMs != null && (step.op != "status" || step.waitMs < 0 || step.waitMs > Rows.MaxWaitMs)))
            throw new ArgumentException("Specify a window and only status, activate or maximize, with minIdleSeconds from 60 to 86400. Only status accepts waitMs (0-10000).");
        try { CheckDesktop(); }
        catch (OperationCanceledException) { return new WindowState { requiredIdleSeconds = seconds, reason = "user_active" }; }
        catch (InvalidOperationException)
        {
            var locked = new WindowState { requiredIdleSeconds = seconds, unlocked = Unlocked() };
            return locked.Result(locked.unlocked == false ? "locked" : "desktop_unavailable");
        }
        var target = Find(app, true).SingleOrDefault(t => t.Token == token);
        if (target == null) return new WindowState { requiredIdleSeconds = seconds, reason = "window_changed" };
        Func<WindowState> sample = () => Sample(target, seconds);
        if (step.op == "maximize") return Maximize(target,sample);
        if (step.op == "status")
        {
            var state = sample();
            // One delayed sample, with no global focus listener and no UIA
            // traversal. The target may have closed, minimized or regained focus.
            if (step.waitMs > 0 && state.unlocked == true && state.foreground == false && state.minimized == false)
            {
                Task.Delay(step.waitMs.Value).Wait();
                state = sample();
            }
            if (observation != null && state.idleSeconds.HasValue) state.inputObservation = observation.Describe(state.last);
            if (state.unlocked == true && state.foreground == true && state.minimized == false)
            {
                state.display = Vision.Geometry(target.Handle);
                if (state.display.client != null && WindowClass(target.Handle,"Chrome_WidgetWin_1"))
                {
                    state.view = CurrentView(target,state.display.ClientRect);
                    if (state.view.visible == 0) state.view.sessionDisplay = SessionDisplay();
                }
            }
            return state;
        }
        // SW_SHOWNOACTIVATE restores the original size/position without requesting focus.
        return Activate(sample, () => ShowWindow(target.Handle, 4), () => SetForegroundWindow(target.Handle));
    }
}
