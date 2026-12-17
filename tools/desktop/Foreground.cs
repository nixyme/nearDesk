using System;
using System.Linq;
using System.Runtime.InteropServices;

internal static partial class Desktop
{
    [StructLayout(LayoutKind.Sequential)]
    struct LastInput { public uint size, time; }
    [DllImport("user32.dll")] static extern bool GetLastInputInfo(ref LastInput input);
    [DllImport("user32.dll")] static extern bool IsWindowEnabled(IntPtr window);
    [DllImport("user32.dll")] static extern bool ShowWindow(IntPtr window, int command);
    [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr window);
    [DllImport("wtsapi32.dll", CharSet=CharSet.Unicode)]
    static extern bool WTSQuerySessionInformation(IntPtr server, int session, int info, out IntPtr data, out int size);
    [DllImport("wtsapi32.dll")] static extern void WTSFreeMemory(IntPtr data);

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
        public bool? unlocked, foreground, minimized;
        public int? idleSeconds;
        public int requiredIdleSeconds;
        public bool activated;
        public string reason;
        // Never serialize the other application's handle or the input tick.
        internal IntPtr front;
        internal uint last;

        internal WindowState Result(string value)
        {
            reason = value;
            return this;
        }

        internal WindowState Evaluate(bool enabled, bool held)
        {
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
        bool enabled = IsWindowEnabled(target.Handle);
        var input = new LastInput { size = (uint)Marshal.SizeOf(typeof(LastInput)) };
        if (GetLastInputInfo(ref input))
        {
            uint elapsed = unchecked((uint)Environment.TickCount - input.time);
            if (elapsed <= Int32.MaxValue) state.idleSeconds = (int)(elapsed / 1000);
            state.last = input.time;
        }
        return state.Evaluate(enabled, InputHeld());
    }

    static readonly int[] MouseAndModifiers = { 1, 2, 4, 5, 6, 16, 17, 18, 27, 91, 92 };

    internal static bool InputHeld()
    {
        foreach (int key in MouseAndModifiers)
            if (GetAsyncKeyState(key) < 0) return true;
        return false;
    }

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
        if (!accepted) return now.Result("foreground_denied");
        if (now.foreground != true || now.minimized != false) return now.Result("foreground_not_confirmed");
        now.activated = true;
        return now.Result("activated");
    }

    static WindowState WindowOperation(string app, string token, Step step)
    {
        int seconds = step.minIdleSeconds ?? 60;
        if (String.IsNullOrWhiteSpace(token) || seconds < 60 || seconds > 86400 ||
            step.id != null || step.name != null || step.control != null || step.row != null ||
            step.key != null || step.type != null || step.snapshot != null || step.text != null ||
            step.expect != null || step.limit != null || step.offset != null)
            throw new ArgumentException("Specify a window and only status or activate, with minIdleSeconds from 60 to 86400.");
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
        if (step.op == "status") return sample();
        // SW_SHOWNOACTIVATE restores the original size/position without requesting focus.
        return Activate(sample, () => ShowWindow(target.Handle, 4), () => SetForegroundWindow(target.Handle));
    }
}
