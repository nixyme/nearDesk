using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Imaging;
using System.Linq;
using System.Runtime.InteropServices;
using System.Threading.Tasks;
using Windows.Graphics.Imaging;
using Windows.Media.Ocr;

// Pixel fallback for apps without an accessibility tree. Only return the requested
// match, never a screenshot or the rest of the recognized text.
internal static class Vision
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
    [DllImport("user32.dll")] static extern bool GetCursorPos(out Point point);
    [DllImport("user32.dll")] static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] static extern bool EnumWindows(Desktop.Visit callback, IntPtr unused);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] static extern bool IsIconic(IntPtr h);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h, out Bounds bounds);
    [DllImport("dwmapi.dll")] static extern int DwmGetWindowAttribute(IntPtr hwnd, int attribute, out int value, int size);

    static Rectangle Visible(IntPtr window)
    {
        Bounds b;
        uint affinity;
        if (!GetWindowDisplayAffinity(window, out affinity) || affinity != 0)
            throw new InvalidOperationException("Capture not available for this window.");
        var p = Point.Empty;
        if (GetForegroundWindow() != window || !GetClientRect(window, out b) || !ClientToScreen(window, ref p))
            throw new InvalidOperationException("Bring the selected window to the foreground.");
        var area = new Rectangle(p, b.Rect.Size);
        if (area.Width <= 0 || area.Height <= 0 || area.Width > OcrEngine.MaxImageDimension ||
            area.Height > OcrEngine.MaxImageDimension || (long)area.Width * area.Height > 16777216)
            throw new InvalidOperationException("Resize the window before OCR.");
        bool reached = false;
        EnumWindows((h, arg) => {
            if (h == window) { reached = true; return false; }
            int hidden;
            Bounds other;
            return !IsWindowVisible(h) || IsIconic(h) ||
                (DwmGetWindowAttribute(h, 14, out hidden, 4) == 0 && hidden != 0) ||
                (GetWindowRect(h, out other) && !area.IntersectsWith(other.Rect));
        }, IntPtr.Zero);
        if (!reached || GetAncestor(WindowFromPoint(area.Location), 2) != window ||
            GetAncestor(WindowFromPoint(new Point(area.Right-1, area.Bottom-1)), 2) != window)
            throw new InvalidOperationException("Window covered or partly off screen.");
        return area;
    }

    static void Capture(SoftwareBitmap image, Rectangle area)
    {
        using (var buffer = image.LockBuffer(BitmapBufferAccessMode.Write))
        using (var view = buffer.CreateReference())
        {
            IntPtr p;
            uint n;
            ((IBytes)view).GetBuffer(out p, out n);
            var plane = buffer.GetPlaneDescription(0);
            if (plane.StartIndex != 0 || plane.Stride < area.Width * 4 || (long)plane.Stride * area.Height > n)
                throw new InvalidOperationException("Invalid pixel buffer.");
            using (var bitmap = new Bitmap(area.Width, area.Height, plane.Stride, PixelFormat.Format32bppRgb, p))
            using (var graphics = Graphics.FromImage(bitmap))
                graphics.CopyFromScreen(area.Location, Point.Empty, area.Size);
        }
    }

    static string Normalize(string text) { return text.Replace(" ", "").Trim(); }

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
                        throw new InvalidOperationException("Text changed before click.");
            }
        }
    }

    static void CheckPoint(IntPtr window, Point at, Point before)
    {
        Point current;
        if (!GetCursorPos(out current) || current != before || GetAncestor(WindowFromPoint(at), 2) != window ||
            Desktop.InputHeld())
            throw new InvalidOperationException("Mouse or keyboard in use, or target covered.");
    }

    static void AtPoint(IntPtr window, Point at, Point before, Action send)
    {
        CheckPoint(window, at, before);
        Point current;
        if (!SetCursorPos(at.X, at.Y)) throw new InvalidOperationException("Pointer unavailable.");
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
        var engine = OcrEngine.TryCreateFromUserProfileLanguages();
        if (engine == null) throw new InvalidOperationException("Windows OCR language unavailable.");
        using (var image = new SoftwareBitmap(BitmapPixelFormat.Bgra8, area.Width, area.Height, BitmapAlphaMode.Ignore))
        {
            Capture(image, area);
            var operation = engine.RecognizeAsync(image);
            var done = new TaskCompletionSource<bool>();
            operation.Completed = (op, state) => done.TrySetResult(true);
            if (!done.Task.Wait(6000)) { operation.Cancel(); throw new TimeoutException("OCR timed out."); }
            var found = Matches(operation.GetResults(), Normalize(text));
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
