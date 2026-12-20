using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Imaging;
using System.Linq;
using System.Runtime.InteropServices;
using System.Threading.Tasks;
using Windows.Graphics.Imaging;
using Windows.Media.Ocr;

// OCR actions disclose matches only. The separate, read-only crop path checks
// protection and ownership before any pixels can leave the worker.
internal static partial class Vision
{
    [ComImport, Guid("5B0D3235-4DBA-4D44-865E-8F1D0E4FD04D"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IBytes { void GetBuffer(out IntPtr address, out uint capacity); }

    [StructLayout(LayoutKind.Sequential)] struct Bounds
    {
        public int left, top, right, bottom;
        public Rectangle Rect { get { return Rectangle.FromLTRB(left, top, right, bottom); } }
    }
    [DllImport("user32.dll")] static extern bool GetClientRect(IntPtr h, out Bounds bounds);
    [DllImport("user32.dll")] static extern bool ClientToScreen(IntPtr h, ref Point point);
    [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] static extern bool GetWindowDisplayAffinity(IntPtr window, out uint affinity);
    [DllImport("user32.dll")] static extern IntPtr GetAncestor(IntPtr h, uint flags);
    [DllImport("user32.dll")] static extern IntPtr WindowFromPoint(Point point);
    [DllImport("user32.dll")] static extern IntPtr MonitorFromPoint(Point point, uint flags);
    [DllImport("user32.dll")] static extern IntPtr MonitorFromWindow(IntPtr h, uint flags);
    [DllImport("user32.dll")] static extern bool GetMonitorInfo(IntPtr h, ref MonitorInfo info);
    [DllImport("user32.dll")] static extern uint GetDpiForWindow(IntPtr h);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out int pid);
    [DllImport("user32.dll")] static extern IntPtr GetDesktopWindow();
    [DllImport("user32.dll")] static extern bool GetCursorPos(out Point point);
    [DllImport("user32.dll")] static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] static extern bool EnumWindows(Desktop.Visit callback, IntPtr unused);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] static extern bool IsIconic(IntPtr h);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h, out Bounds bounds);
    [DllImport("dwmapi.dll")] static extern int DwmGetWindowAttribute(IntPtr hwnd, int attribute, out int value, int size);

    [StructLayout(LayoutKind.Sequential)] struct MonitorInfo
    {
        internal int size;
        internal Bounds monitor, work;
        internal uint flags;
    }

    internal sealed class Frame
    {
        public int[] client, monitor;
        public uint dpi;
        internal IntPtr Monitor;
        internal Rectangle ClientRect { get { return new Rectangle(client[0],client[1],client[2],client[3]); } }
        internal string Diff(Frame before)
        {
            if (before == null || monitor == null || before.monitor == null || dpi == 0 || before.dpi == 0) return "unknown";
            if (monitor[0] != before.monitor[0] || monitor[1] != before.monitor[1]) return "monitor_changed";
            if (monitor[2] != before.monitor[2] || monitor[3] != before.monitor[3]) return "resolution_changed";
            if (Monitor != before.Monitor) return "monitor_changed";
            if (dpi != before.dpi) return "dpi_changed";
            return client.SequenceEqual(before.client) ? "stable" : "client_changed";
        }
    }

    internal static Frame Geometry(IntPtr window)
    {
        var monitor = MonitorFromWindow(window, 0);
        var info = new MonitorInfo { size = Marshal.SizeOf(typeof(MonitorInfo)) };
        var origin = Point.Empty;
        Bounds client;
        if (monitor == IntPtr.Zero || !GetMonitorInfo(monitor, ref info) || !GetClientRect(window, out client) ||
            !ClientToScreen(window, ref origin)) return new Frame();
        var m = info.monitor.Rect;
        return new Frame { Monitor = monitor, monitor = new[] { m.X, m.Y, m.Width, m.Height },
            client = new[] { origin.X, origin.Y, client.Rect.Width, client.Rect.Height }, dpi = GetDpiForWindow(window) };
    }

    // Only clipped geometry and a coarse relationship may leave the worker.
    // A rectangle is a conservative exclusion, even for a click-through overlay.
    internal sealed class Obstruction
    {
        public string relation;
        public int[] rect;
        internal Rectangle Box { get { return new Rectangle(rect[0], rect[1], rect[2], rect[3]); } }
    }

    // Split at the exact clipped edges, including same-process occluders.
    internal static Rectangle[] Uncovered(Rectangle area, IEnumerable<Rectangle> blocked)
    {
        var parts = new List<Rectangle> { area };
        foreach (var box in blocked)
        {
            for (int i = parts.Count-1; i >= 0; --i)
            {
                var r = parts[i];
                var b = Rectangle.Intersect(r, box);
                if (b.Width <= 0 || b.Height <= 0) continue;
                parts.RemoveAt(i);
                if (r.Top < b.Top) parts.Add(Rectangle.FromLTRB(r.Left,r.Top,r.Right,b.Top));
                if (r.Bottom > b.Bottom) parts.Add(Rectangle.FromLTRB(r.Left,b.Bottom,r.Right,r.Bottom));
                if (r.Left < b.Left) parts.Add(Rectangle.FromLTRB(r.Left,b.Top,b.Left,b.Bottom));
                if (r.Right > b.Right) parts.Add(Rectangle.FromLTRB(b.Right,b.Top,r.Right,b.Bottom));
                if (parts.Count > 128) throw new PointException("too_many_fragments", "region");
            }
        }
        return parts.ToArray();
    }

    internal static string CheckVisibleParts(IntPtr window, Rectangle[] parts)
    {
        if (parts.Length == 0) return "fully_covered";
        foreach (var r in parts)
        {
            string reason = PointOwner(window, r.Location) ?? PointOwner(window, new Point(r.Right-1,r.Top)) ??
                PointOwner(window, new Point(r.Left,r.Bottom-1)) ?? PointOwner(window, new Point(r.Right-1,r.Bottom-1)) ??
                PointOwner(window, new Point(r.X+r.Width/2,r.Y+r.Height/2));
            if (reason != null) return reason;
        }
        return null;
    }

    internal static string Cover(IntPtr window, Rectangle required, List<Obstruction> hits = null)
    {
        string reason = "window_order_unavailable";
        EnumWindows((h, arg) => {
            if (h == window) { reason = null; return false; }
            int hidden;
            Bounds other;
            if (!IsWindowVisible(h) || IsIconic(h) ||
                (DwmGetWindowAttribute(h, 14, out hidden, 4) == 0 && hidden != 0)) return true;
            if (!GetWindowRect(h, out other)) return false;
            var overlap = Rectangle.Intersect(required, other.Rect);
            if (overlap.Width <= 0 || overlap.Height <= 0) return true;
            string relation = OtherTop(window, h);
            if (hits == null || relation == "point_owner_unavailable") { reason = relation; return false; }
            if (hits.Count == 32) { reason = "too_many_overlays"; return false; }
            hits.Add(new Obstruction { relation = relation, rect = new[] { overlap.X, overlap.Y, overlap.Width, overlap.Height } });
            return true;
        }, IntPtr.Zero);
        return reason;
    }

    internal static string CapturePolicy(IntPtr window)
    {
        uint affinity;
        if (!GetWindowDisplayAffinity(window, out affinity)) return "affinity_unavailable";
        return affinity == 0 ? null : "capture_protected";
    }

    static Rectangle Visible(IntPtr window, Rectangle? region = null)
    {
        Bounds b;
        var policy = CapturePolicy(window);
        if (policy != null) throw new PointException(policy, "region");
        var p = Point.Empty;
        if (GetForegroundWindow() != window || !GetClientRect(window, out b) || !ClientToScreen(window, ref p))
            throw new InvalidOperationException("Bring the selected window to the foreground.");
        var area = new Rectangle(p, b.Rect.Size);
        var required = region ?? area;
        if (required.Width <= 0 || required.Height <= 0 || !area.Contains(required))
            throw new InvalidOperationException("Region outside the selected window.");
        if (required.Width > OcrEngine.MaxImageDimension || required.Height > OcrEngine.MaxImageDimension ||
            (long)required.Width * required.Height > 16777216)
            throw new InvalidOperationException("Resize the region before OCR.");
        var reason = Cover(window, required) ?? PointOwner(window, required.Location) ??
            PointOwner(window, new Point(required.Right-1, required.Bottom-1));
        if (reason != null) throw new PointException(reason, "region");
        return area;
    }

    static void Capture(SoftwareBitmap image, Rectangle area)
    {
        Paint(image, graphics => graphics.CopyFromScreen(area.Location, Point.Empty, area.Size));
    }

    internal static void Paint(SoftwareBitmap image, Action<Graphics> paint)
    {
        WithBitmap(image, bitmap => { using (var graphics = Graphics.FromImage(bitmap)) paint(graphics); });
    }

    static void WithBitmap(SoftwareBitmap image, Action<Bitmap> use)
    {
        var area = new Rectangle(0, 0, image.PixelWidth, image.PixelHeight);
        using (var buffer = image.LockBuffer(BitmapBufferAccessMode.ReadWrite))
        using (var view = buffer.CreateReference())
        {
            IntPtr p;
            uint n;
            ((IBytes)view).GetBuffer(out p, out n);
            var plane = buffer.GetPlaneDescription(0);
            if (plane.StartIndex != 0 || plane.Stride < area.Width * 4 || (long)plane.Stride * area.Height > n)
                throw new InvalidOperationException("Invalid pixel buffer.");
            using (var bitmap = new Bitmap(area.Width, area.Height, plane.Stride, PixelFormat.Format32bppRgb, p))
                use(bitmap);
        }
    }

    internal static string Normalize(string text) { return text.Replace(" ", "").Trim(); }

    internal static bool SafeLabel(string text)
    {
        return OpenSkyControls.Safe(new ControlInfo { name = text, width = 1, height = 1 }) &&
            !Rows.Sensitive.IsMatch(Normalize(text));
    }

    static OcrResult Recognize(SoftwareBitmap image)
    {
        var engine = OcrEngine.TryCreateFromUserProfileLanguages();
        if (engine == null) throw new InvalidOperationException("Windows OCR language unavailable.");
        var operation = engine.RecognizeAsync(image);
        var done = new TaskCompletionSource<bool>();
        operation.Completed = (op, state) => done.TrySetResult(true);
        if (!done.Task.Wait(6000)) { operation.Cancel(); throw new TimeoutException("OCR timed out."); }
        return operation.GetResults();
    }

    static List<Rectangle> Matches(OcrResult result, string text)
    {
        var found = new List<Rectangle>();
        foreach (var line in result.Lines)
        {
            bool whole = Normalize(line.Text) == text;
            var box = Rectangle.Empty;
            foreach (var word in line.Words)
            {
                var r = word.BoundingRect;
                var part = new Rectangle((int)r.X, (int)r.Y, (int)r.Width, (int)r.Height);
                if (!whole && Normalize(word.Text) == text && !part.IsEmpty) found.Add(part);
                box = box.IsEmpty ? part : Rectangle.Union(box, part);
            }
            if (whole && !box.IsEmpty) found.Add(box);
        }
        return found;
    }

    [DllImport("msvcrt.dll", CallingConvention=CallingConvention.Cdecl)]
    static extern int memcmp(IntPtr a, IntPtr b, UIntPtr length);

    // Reject a result that became stale while Windows was recognizing the text.
    static void VerifyLabel(SoftwareBitmap image, Rectangle area, Rectangle box)
    {
        if (box.Width <= 0 || box.Height <= 0 || !new Rectangle(Point.Empty, area.Size).Contains(box))
            throw new InvalidOperationException("Invalid OCR bounds.");
        var region = box;
        region.Offset(area.Location);
        using (var now = new SoftwareBitmap(BitmapPixelFormat.Bgra8, box.Width, box.Height, BitmapAlphaMode.Ignore))
        {
            Capture(now, region);
            ComparePixels(image, now, box);
        }
    }

    internal static void ComparePixels(SoftwareBitmap image, SoftwareBitmap now, Rectangle box)
    {
        if (now.PixelWidth != box.Width || now.PixelHeight != box.Height ||
            !new Rectangle(0,0,image.PixelWidth,image.PixelHeight).Contains(box))
            throw new InvalidOperationException("Invalid comparison bounds.");
        using (var a = image.LockBuffer(BitmapBufferAccessMode.Read))
        using (var b = now.LockBuffer(BitmapBufferAccessMode.Read))
        using (var va = a.CreateReference())
        using (var vb = b.CreateReference())
        {
            IntPtr first, second;
            uint size;
            ((IBytes)va).GetBuffer(out first, out size);
            ((IBytes)vb).GetBuffer(out second, out size);
            int from = a.GetPlaneDescription(0).Stride, to = b.GetPlaneDescription(0).Stride;
            for (int y = 0; y < box.Height; ++y)
                if (memcmp(first + (box.Y+y)*from + box.X*4, second + y*to, (UIntPtr)(box.Width*4)) != 0)
                    throw new InvalidOperationException("Visible pixels changed during verification.");
        }
    }

    // Return only a relationship. Do not query names, UIA or accessibility
    // providers on another top-level window, even for the selected process.
    internal static string PointOwner(IntPtr window, Point at)
    {
        if (MonitorFromPoint(at, 0) == IntPtr.Zero) return "off_screen";
        var hit = WindowFromPoint(at);
        if (hit == IntPtr.Zero) return "window_at_point_unavailable";
        var root = GetAncestor(hit, 2);
        if (root == IntPtr.Zero) return "point_root_unavailable";
        if (root == window) return null;
        if (root == GetDesktopWindow()) return "desktop_at_point";
        return OtherTop(window, root);
    }

    static string OtherTop(IntPtr window, IntPtr root)
    {
        int owner, other;
        if (GetWindowThreadProcessId(window, out owner) == 0 || GetWindowThreadProcessId(root, out other) == 0)
            return "point_owner_unavailable";
        return owner == other ? "other_top_same_process" : "other_top_process";
    }

    internal static string PointFailure(IntPtr window, Point at, Point before, Point? current, bool held)
    {
        if (!current.HasValue) return "pointer_unavailable";
        if (current.Value != before) return "pointer_moved";
        if (held) return "input_held";
        return PointOwner(window, at);
    }

    internal sealed class PointException : InvalidOperationException
    {
        internal readonly string Reason, Stage, ProviderIssue;
        internal PointException(string reason, string stage, string providerIssue = null) : base("Point check stage=" + stage + ", reason=" + reason + ".")
        { Reason = reason; Stage = stage; ProviderIssue = providerIssue; }
    }

    internal static void CheckPoint(IntPtr window, Point at, Point before, string stage = "point")
    {
        Point current;
        var reason = PointFailure(window, at, before, GetCursorPos(out current) ? current : (Point?)null, Desktop.InputHeld());
        if (reason != null) throw new PointException(reason, stage);
    }

    internal static Point Pointer()
    {
        Point point;
        if (!GetCursorPos(out point)) throw new PointException("pointer_unavailable", "pointer");
        return point;
    }

    internal static void Move(IntPtr window, Point at, Point before)
    {
        CheckPoint(window, at, before);
        if (GetForegroundWindow() != window || !SetCursorPos(at.X, at.Y))
            throw new InvalidOperationException("Pointer unavailable or foreground changed.");
    }

    static void AtPoint(IntPtr window, Point at, Point before, Action send)
    {
        Move(window, at, before);
        Point current;
        try
        {
            if (!GetCursorPos(out current) || current != at || GetForegroundWindow() != window ||
                GetAncestor(WindowFromPoint(at), 2) != window)
                throw new InvalidOperationException("Target changed.");
            send();
        }
        finally
        {
            if (GetCursorPos(out current) && current == at) SetCursorPos(before.X, before.Y);
        }
    }

    public static void Scroll(IntPtr window, System.Windows.Rect box, OpenSky sky, string direction)
    {
        Point before;
        if (box.IsEmpty || !GetCursorPos(out before)) throw new InvalidOperationException("Scroll target unavailable.");
        var at = new Point((int)(box.Left + box.Width/2), (int)(box.Top + box.Height/2));
        AtPoint(window, at, before, () => sky.Send("scroll " + direction, "scroll"));
    }

    public static object Find(Desktop.Target target, string text, OpenSky sky)
    {
        var window = target.Handle;
        if (String.IsNullOrWhiteSpace(text)) throw new ArgumentException("Specify exact text.");
        var area = Visible(window);
        Point before;
        if (!GetCursorPos(out before)) throw new InvalidOperationException("No interactive pointer.");
        using (var image = new SoftwareBitmap(BitmapPixelFormat.Bgra8, area.Width, area.Height, BitmapAlphaMode.Ignore))
        {
            Capture(image, area);
            var found = Matches(Recognize(image), Normalize(text));
            target.CheckForeground();
            if (Visible(window) != area) throw new InvalidOperationException("Window moved.");
            if (sky == null) return new { matches = found.Count };
            if (found.Count != 1) throw new InvalidOperationException("Expected one visible text match, found " + found.Count + ".");
            var box = found[0];
            var point = new Point(area.X + box.X + box.Width/2, area.Y + box.Y + box.Height/2);
            // Reuse the upstream hit test. Never send a pointer click after attempting Invoke.
            var view = OpenSkyControls.Probe(target, point.X, point.Y);
            var item = view.controls.Count == 1 ? view.controls[0] : null;
            bool button = item != null && item.role == "button";
            if (button && (!OpenSkyControls.Safe(item) || Normalize(item.name) != Normalize(text)))
                throw new InvalidOperationException("OpenSky button does not match the visible text.");
            if (!button) sky.Prepare();
            target.CheckForeground();
            if (Visible(window) != area) throw new InvalidOperationException("Window moved.");
            VerifyLabel(image, area, box);
            if (button)
            {
                CheckPoint(window, point, before);
                OpenSkyControls.Press(target, view);
                return new { sent = "clickText", via = "OpenSky", method = "UIA" };
            }
            AtPoint(window, point, before, () => sky.Send("click", "click"));
            return new { sent = "clickText", via = "OpenSky", method = "pointer" };
        }
    }
}
