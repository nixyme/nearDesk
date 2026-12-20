using System;
using System.Collections.Generic;
using System.Drawing;
using System.Linq;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Windows.Automation;
using Windows.Graphics.Imaging;
using Acc = Accessibility.IAccessible;
using FrameLeaf = System.Tuple<int,int,int,int>;
using Rect = System.Windows.Rect;
using UI = System.Windows.Automation.AutomationElement;

internal sealed partial class Rows
{
    List<Rect> excluded;
    Vision.Reading region;
    internal void DiscardRegion() { region = null; }

    internal static Rows RegionReceipt(string window, Vision.Reading result, out string id)
    {
        var receipt = new Rows(window) { region = result };
        id = receipt.snapshot;
        receipt.age.Start();
        return receipt;
    }

    internal Vision.Reading TakeRegion(string target, string id, bool image = false)
    {
        var result = region;
        region = null;
        if (result == null || (result.Image != null) != image || !Matches(target, id))
            throw new InvalidOperationException("Region missing, expired or spent.");
        return result;
    }

    internal Cell ImageAnchor(RegionAnchor selector, Rectangle area)
    {
        var cell = Anchor(selector);
        var box = new Rect(area.X,area.Y,area.Width,area.Height);
        if (excluded == null || excluded.Any(r => !r.IsEmpty && r.IntersectsWith(box)))
            throw new Vision.PointException("protected_region","image");
        if (cell.Type != "Text" || !UniqueLabel(cell.Name) || cell.Bounds.IntersectsWith(box))
            throw new Vision.PointException("unique_text_required","image");
        return cell;
    }

    internal Cell Anchor(RegionAnchor selector)
    {
        if (selector == null || String.IsNullOrEmpty(selector.row) || String.IsNullOrEmpty(selector.key) ||
            String.IsNullOrWhiteSpace(selector.name) || selector.name.Length > 180 || Sensitive.IsMatch(selector.name))
            throw new ArgumentException("Each boundary must specify row, key and exact visible name.");
        var cell = Resolve(new Step { op = "regionText", row = selector.row, key = selector.key, name = selector.name });
        if (cell.Bounds != cell.Original || cell.Bounds.IsEmpty) throw new InvalidOperationException("Clipped boundary.");
        return cell;
    }

    internal Rectangle RegionBounds(RegionAnchor[] anchors, int pid)
    {
        if (anchors == null || anchors.Length < 1 || anchors.Length > 2 || excluded == null)
            throw new ArgumentException("Specify a dialog anchor or two visible boundaries.");
        var first = Anchor(anchors[0]);
        Rect box = first.Bounds;
        if (anchors.Length == 2)
        {
            var second = Anchor(anchors[1]);
            if (first == second || first.Bounds.IntersectsWith(second.Bounds))
                throw new InvalidOperationException("Expected two distinct boundaries.");
            box.Union(second.Bounds);
        }
        else
        {
            // A single label cannot imply an arbitrary crop. Require actual dialog semantics.
            var node = first.Element;
            bool dialog = false;
            for (int i = 0; i < 16 && node != null; ++i, node = TreeWalker.ControlViewWalker.GetParent(node))
            {
                var info = node.Current;
                if (info.ProcessId != pid || info.IsOffscreen || info.IsPassword || info.ControlType == ControlType.Document ||
                    info.ControlType == ControlType.Edit || info.NativeWindowHandle != 0) break;
                var aria = AutomationProperty.LookupById(30101); // UIA_AriaRolePropertyId, if supported by this framework
                var role = aria == null ? null : node.GetCurrentPropertyValue(aria, true) as string;
                if (role != "dialog" && role != "alertdialog" && info.ControlType != ControlType.Window &&
                    info.LocalizedControlType != "对话框" && info.LocalizedControlType != "dialog") continue;
                box = info.BoundingRectangle;
                dialog = box.Contains(first.Bounds);
                break;
            }
            if (!dialog) throw new InvalidOperationException("No enclosing dialog. Supply two exact visible boundaries.");
        }
        if (box.IsEmpty || box.Width < 40 || box.Height < 20 || box.Width > 1800 || box.Height > 1200 ||
            box.Width * box.Height > 1200000 || excluded.Any(r => !r.IsEmpty && r.IntersectsWith(box)))
            throw new InvalidOperationException("Region too large, editable, protected or unavailable.");
        return Rectangle.FromLTRB((int)Math.Ceiling(box.Left), (int)Math.Ceiling(box.Top),
            (int)Math.Floor(box.Right), (int)Math.Floor(box.Bottom));
    }
}

internal static partial class Vision
{
    // Ask the provider for protection candidates in one call. A positioned child
    // can enter the crop even when its parent is outside. Never request a page's
    // names or values. Only unmasked labels in the crop need a name recheck.
    internal static Rectangle[] CropMasks(UI root, int pid, Rectangle area, Desktop.CropChildren surface = null,
        string stage = "crop_masks", HashSet<FrameLeaf> frameLeaves = null)
    {
        var region = new Rect(area.X, area.Y, area.Width, area.Height);
        var masks = new HashSet<Rectangle>();
        var cache = new CacheRequest { TreeFilter = Automation.RawViewCondition };
        foreach (var property in new[] { UI.ProcessIdProperty, UI.ControlTypeProperty, UI.BoundingRectangleProperty,
            UI.IsPasswordProperty, UI.IsValuePatternAvailableProperty, UI.IsKeyboardFocusableProperty, UI.IsOffscreenProperty })
            cache.Add(property);
        var owner = root.GetUpdatedCache(cache).Cached;
        if (owner.ProcessId != pid || owner.IsPassword || owner.IsOffscreen || !owner.BoundingRectangle.IntersectsWith(region))
            throw new InvalidOperationException("Crop provider changed or unavailable.");
        var filter = new OrCondition(new NotCondition(new PropertyCondition(UI.ProcessIdProperty,pid)),
            new NotCondition(new PropertyCondition(UI.IsPasswordProperty,false)),
            new PropertyCondition(UI.ControlTypeProperty,ControlType.Edit),
            new PropertyCondition(UI.ControlTypeProperty,ControlType.ComboBox),
            new PropertyCondition(UI.ControlTypeProperty,ControlType.Group),
            new PropertyCondition(UI.ControlTypeProperty,ControlType.Custom),
            new PropertyCondition(UI.ControlTypeProperty,ControlType.Text),
            new PropertyCondition(UI.ControlTypeProperty,ControlType.Image));
        AutomationElementCollection items;
        using (cache.Activate()) items = root.FindAll(TreeScope.Descendants, filter);
        if (items.Count > 16384) throw new PointException("candidate_limit",stage);
        var labels = new List<UI>();
        foreach (UI child in items)
        {
            var info = child.Cached;
            var box = info.BoundingRectangle;
            var type = info.ControlType;
            bool field = info.IsPassword || type == ControlType.Edit || type == ControlType.ComboBox ||
                ((type == ControlType.Custom || type == ControlType.Group) &&
                    (info.IsKeyboardFocusable || (bool)child.GetCachedPropertyValue(UI.IsValuePatternAvailableProperty)));
            if (box.IsEmpty || box.Width <= 0 || box.Height <= 0)
            {
                if (field && !info.IsOffscreen)
                {
                    if (frameLeaves == null) throw new InvalidOperationException("Cannot locate a protected field.");
                    if (info.ProcessId != pid || info.IsPassword || type != ControlType.Edit || info.IsKeyboardFocusable)
                        throw new PointException("unlocated_field",stage);
                    if (frameLeaves.Count >= 16) throw new PointException("frame_leaf_limit",stage);
                    var proof = Desktop.FrameEdit(root,pid,child,area,stage);
                    if (!frameLeaves.Add(proof)) throw new PointException("frame_leaf_duplicate",stage);
                }
                continue;
            }
            if (!box.IntersectsWith(region)) continue;
            if (info.ProcessId != pid)
            {
                // Only the directly owned, independently verified compositor leaf.
                if (!field && surface != null && surface.IsSurfaceLeaf(child) &&
                    root.Equals(TreeWalker.RawViewWalker.GetParent(child))) continue;
                throw new InvalidOperationException("Crop contains another process.");
            }
            if (field)
            {
                var mask = Rectangle.FromLTRB((int)Math.Floor(box.Left)-2, (int)Math.Floor(box.Top)-2,
                    (int)Math.Ceiling(box.Right)+2, (int)Math.Ceiling(box.Bottom)+2);
                mask.Intersect(area);
                if (mask == area) throw new InvalidOperationException("Crop inside a protected field.");
                mask.Offset(-area.X, -area.Y);
                masks.Add(mask);
                if (masks.Count > 128) throw new PointException("mask_limit",stage);
            }
            else if (type == ControlType.Text || type == ControlType.Image) labels.Add(child);
        }
        var name = new CacheRequest { AutomationElementMode = AutomationElementMode.None };
        foreach (var property in new[] { UI.ProcessIdProperty, UI.IsPasswordProperty, UI.BoundingRectangleProperty,
            UI.ControlTypeProperty, UI.NameProperty }) name.Add(property);
        int checkedLabels = 0;
        foreach (var child in labels)
        {
            var box = child.Cached.BoundingRectangle;
            var part = Rect.Intersect(box,region);
            if (part.Width <= 0 || part.Height <= 0 || masks.Any(m =>
                new Rect(m.X+area.X,m.Y+area.Y,m.Width,m.Height).Contains(part))) continue;
            if (++checkedLabels > 1024) throw new PointException("label_limit",stage);
            var label = child.GetUpdatedCache(name).Cached;
            if (label.ProcessId != pid || label.IsPassword || label.BoundingRectangle != box ||
                label.ControlType != child.Cached.ControlType || Rows.Sensitive.IsMatch(Normalize(label.Name ?? "")))
                throw new InvalidOperationException("Protected or changed label in crop.");
        }
        return masks.OrderBy(m => m.Top).ThenBy(m => m.Left).ThenBy(m => m.Width).ThenBy(m => m.Height).ToArray();
    }

    // Compose the outgoing image exclusively from approved source rectangles.
    internal static void PaintParts(SoftwareBitmap image, Rectangle area, Rectangle[] parts,
        Action<Graphics,Rectangle,Point> copy)
    {
        Paint(image, graphics => {
            graphics.Clear(Color.Black);
            foreach (var part in parts)
                copy(graphics, part, new Point(part.Left - area.Left, part.Top - area.Top));
        });
    }

    internal static Size PreviewSize(Size size)
    {
        var scale = Math.Min(1,Math.Min(960.0/size.Width,Math.Min(640.0/size.Height,
            Math.Sqrt(400000.0/size.Width/size.Height))));
        return new Size(Math.Max(1,(int)(size.Width*scale)),Math.Max(1,(int)(size.Height*scale)));
    }

    // Classify pixels at native resolution. A thumbnail alone can hide small
    // credentials from OCR. Black out entire suspect lines before resampling.
    internal static Rectangle[] PrivateLines(SoftwareBitmap image)
    {
        var lines = new List<Rectangle>();
        foreach (var line in Recognize(image).Lines)
        {
            if (SafeLabel(line.Text.Trim()) && SafeLabel(Normalize(line.Text))) continue;
            if (line.Words.Count == 0 || lines.Count == 128) throw new PointException("unsafe_ocr","preview");
            int top = (int)Math.Floor(line.Words.Min(w=>w.BoundingRect.Top));
            int bottom = (int)Math.Ceiling(line.Words.Max(w=>w.BoundingRect.Bottom));
            if (top < 0 || top >= bottom || bottom > image.PixelHeight) throw new PointException("unsafe_ocr","preview");
            lines.Add(Rectangle.FromLTRB(0,Math.Max(0,top-4),image.PixelWidth,Math.Min(image.PixelHeight,bottom+4)));
        }
        return lines.ToArray();
    }

    internal static string CropPng(SoftwareBitmap image)
    {
        if (PrivateLines(image).Length != 0)
            throw new InvalidOperationException("Potentially sensitive pixels. Choose a different region.");
        using (var data = new System.IO.MemoryStream())
        {
            WithBitmap(image, bitmap => bitmap.Save(data, System.Drawing.Imaging.ImageFormat.Png));
            if (data.Length > 1400000) throw new InvalidOperationException("Image too large. Narrow the region.");
            return Convert.ToBase64String(data.GetBuffer(), 0, (int)data.Length);
        }
    }

    internal static string PreviewPng(SoftwareBitmap image, Size size, out bool redacted)
    {
        var privateLines = PrivateLines(image);
        redacted = privateLines.Length != 0;
        if (redacted) Paint(image,g=>g.FillRectangles(Brushes.Black,privateLines));
        using (var small = new SoftwareBitmap(BitmapPixelFormat.Bgra8,size.Width,size.Height,BitmapAlphaMode.Ignore))
        {
            WithBitmap(image,source=>Paint(small,g=> {
                g.InterpolationMode = System.Drawing.Drawing2D.InterpolationMode.HighQualityBicubic;
                g.DrawImage(source,new Rectangle(Point.Empty,size),0,0,source.Width,source.Height,GraphicsUnit.Pixel);
            }));
            return CropPng(small);
        }
    }

    internal static bool IntersectsWindow(IntPtr h, Rectangle area)
    {
        Bounds b;
        return !GetWindowRect(h, out b) || b.Rect.IntersectsWith(area);
    }

    // Only the intersection is disclosed, never the child's full bounds.
    internal static Rectangle? ChildIntersection(IntPtr h, Rectangle area)
    {
        Bounds b;
        return GetWindowRect(h, out b) ? Rectangle.Intersect(area, b.Rect) : (Rectangle?)null;
    }

    internal static bool FillsClient(IntPtr h, Rectangle client)
    {
        Bounds b;
        return GetWindowRect(h, out b) && b.Rect == client;
    }

    [DllImport("user32.dll")] static extern bool IsChild(IntPtr parent, IntPtr child);

    internal static string ChildPoint(IntPtr root, IntPtr child, Point point)
    {
        var hit = WindowFromPoint(point);
        if (hit == IntPtr.Zero) return "unavailable";
        if (GetAncestor(hit, 2) != root) return "other_top";
        if (hit == child) return "self";
        if (hit == root) return "root";
        return IsChild(child, hit) ? "descendant" : "other_child";
    }

    [DllImport("user32.dll")] static extern bool PrintWindow(IntPtr window, IntPtr dc, uint flags);
    [DllImport("gdi32.dll")] static extern int IntersectClipRect(IntPtr dc, int left, int top, int right, int bottom);
    [DllImport("gdi32.dll")] static extern int ExcludeClipRect(IntPtr dc, int left, int top, int right, int bottom);

    // PrintWindow can reset the viewport origin. Clip in physical client
    // coordinates and copy only approved fragments into a black crop. The
    // cross-process paint is bounded by the worker's read-only deadline.
    internal static void DrawLayerParts(SoftwareBitmap image, IntPtr window, Frame frame, Rectangle area,
        Rectangle[] parts, bool second)
    {
        int x = area.Left-frame.client[0], y = area.Top-frame.client[1];
        var clip = new Rectangle(x,y,area.Width,area.Height);
        if (x < 0 || y < 0 || clip.Right > frame.client[2] || clip.Bottom > frame.client[3] ||
            (long)clip.Right*clip.Bottom > 16777216) throw new PointException("layer_too_large", "crop_layer");
        using (var backing = new Bitmap(clip.Right,clip.Bottom,System.Drawing.Imaging.PixelFormat.Format32bppRgb))
        {
            using (var graphics = Graphics.FromImage(backing))
            {
                graphics.FillRectangle(second ? Brushes.Magenta : Brushes.Lime,clip);
                var dc = graphics.GetHdc();
                try
                {
                    if (IntersectClipRect(dc,x,y,clip.Right,clip.Bottom) <= 1)
                        throw new PointException("dc_unavailable", "crop_layer");
                    foreach (var r in Uncovered(area,parts))
                        if (ExcludeClipRect(dc,r.Left-frame.client[0],r.Top-frame.client[1],r.Right-frame.client[0],r.Bottom-frame.client[1]) <= 1)
                            throw new PointException("clip_failed", "crop_layer");
                    if (!PrintWindow(window,dc,3)) // PW_CLIENTONLY | PW_RENDERFULLCONTENT
                        throw new PointException("target_render_failed", "crop_layer");
                }
                finally { graphics.ReleaseHdc(dc); }
            }
            PaintParts(image,area,parts,(g,source,at) => {
                source.Offset(-frame.client[0],-frame.client[1]);
                g.DrawImage(backing,new Rectangle(at,source.Size),source,GraphicsUnit.Pixel);
            });
        }
    }

    internal static object ReadCrop(Desktop.Target target, Rectangle area, Frame frame, Action guard, Rectangle[] visible,
        bool targetOnly, Desktop.CropChildren surface = null, bool verifyFrame = false, bool preview = false,
        Reading binding = null, Action rebind = null)
    {
        if (preview && (!targetOnly || !verifyFrame)) throw new PointException("target_only_required","preview");
        if (surface != null && (!targetOnly || !surface.d3dCandidate || surface.Root != target.Handle || surface.Area != area))
            throw new PointException("unverified_surface", "crop");
        guard();
        var root = UI.FromHandle(target.Handle);
        var protection = System.Diagnostics.Stopwatch.StartNew();
        var first = targetOnly && verifyFrame ? new HashSet<FrameLeaf>() : null;
        var masks = CropMasks(root, target.Owner, area, surface, frameLeaves:first);
        protection.Stop();
        if (binding != null && (!targetOnly || !verifyFrame || preview || binding.Area != area || masks.Length != 0 ||
            visible.Length != 1 || visible[0] != area)) throw new PointException("masked_or_covered","image");
        var blocked = masks.Select(r => new Rectangle(r.X+area.X,r.Y+area.Y,r.Width,r.Height)).ToArray();
        var parts = visible.SelectMany(r => Uncovered(r, blocked)).Take(129).ToArray();
        if (parts.Length == 0 || parts.Length > 128) throw new PointException("no_safe_fragments", "crop");
        Action<SoftwareBitmap,bool> capture = (destination,second) => {
            guard();
            var reason = CheckVisibleParts(target.Handle, parts);
            if (reason != null) throw new PointException(reason, "crop_point");
            if (targetOnly) DrawLayerParts(destination,target.Handle,frame,area,parts,second);
            else PaintParts(destination, area, parts, (g, source, offset) => g.CopyFromScreen(source.Location, offset, source.Size));
            guard();
        };
        using (var image = new SoftwareBitmap(BitmapPixelFormat.Bgra8, area.Width, area.Height, BitmapAlphaMode.Ignore))
        {
            capture(image,false);
            bool confirming = binding != null && binding.Pixels != null;
            var png = preview || confirming ? null : CropPng(image);
            if (binding != null) binding.CheckPixels(image);
            guard();
            protection.Start();
            var secondPass = first == null ? null : new HashSet<FrameLeaf>();
            if (!masks.SequenceEqual(CropMasks(root, target.Owner, area, surface, "crop_recheck",secondPass)) ||
                (first != null && !first.SetEquals(secondPass)))
                throw new InvalidOperationException("Protected regions changed during crop.");
            protection.Stop();
            if (rebind != null) rebind();
            using (var now = new SoftwareBitmap(BitmapPixelFormat.Bgra8, area.Width, area.Height, BitmapAlphaMode.Ignore))
            {
                capture(now,true);
                ComparePixels(image, now, new Rectangle(Point.Empty, area.Size));
            }
            var size = preview ? PreviewSize(area.Size) : area.Size;
            bool redacted = false;
            if (preview) { png = PreviewPng(image,size,out redacted); guard(); }
            return new { readOnly = true, rect = new[] { area.X, area.Y, area.Width, area.Height },
                frame.dpi, scale = frame.dpi / 96.0, imageSize = new[] {size.Width,size.Height},
                masked = redacted || masks.Length != 0 || visible.Length != 1 || visible[0] != area,
                protectionMs = protection.ElapsedMilliseconds, pngBase64 = png };
        }
    }

    internal sealed class Label
    {
        public string name;
        public int[] rect;
        internal Rectangle Box;
        internal bool Ambiguous;
    }

    internal sealed class Reading
    {
        internal RegionAnchor[] Anchors;
        internal Rectangle Area;
        internal string Phrase;
        internal uint Input;
        internal Label[] Items;
        internal byte[] Pixels;
        internal Desktop.ImageBinding Image;

        internal void CheckPixels(SoftwareBitmap image)
        {
            var digest = Digest(image);
            if (Pixels == null) Pixels = digest;
            else if (!Pixels.SequenceEqual(digest)) throw new PointException("pixels_changed","image");
        }

        // Treat small recognition differences as ambiguity, never as a positive
        // match. E.g. a single glyph may become two glyphs on a different background.
        internal static bool Confusable(string left, string right)
        {
            left = Normalize(left).ToUpperInvariant();
            right = Normalize(right).ToUpperInvariant();
            int limit = Math.Min(3, Math.Max(1, Math.Max(left.Length, right.Length) / 4));
            if (Math.Abs(left.Length - right.Length) > limit) return false;
            var distance = Enumerable.Range(0, right.Length + 1).ToArray();
            for (int i = 1; i <= left.Length; i++)
            {
                int diagonal = distance[0];
                distance[0] = i;
                for (int j = 1; j <= right.Length; j++)
                {
                    int previous = distance[j];
                    distance[j] = Math.Min(1 + Math.Min(distance[j-1], previous), diagonal + (left[i-1] == right[j-1] ? 0 : 1));
                    diagonal = previous;
                }
            }
            return distance[right.Length] <= limit;
        }

        internal Label Unique(string text)
        {
            var found = Items.Where(c => c.name == text).ToArray();
            if (found.Length != 1 || found[0].Ambiguous)
                throw new InvalidOperationException("Expected one complete, unambiguous region label.");
            return found[0];
        }

        internal Rectangle Recheck(Reading current, string name)
        {
            var choice = Unique(name);
            if (current.Area != Area || current.Unique(name).Box != choice.Box || !Pixels.SequenceEqual(current.Pixels))
                throw new InvalidOperationException("Region or label changed. No click sent.");
            return choice.Box;
        }
    }

    static byte[] Digest(SoftwareBitmap image)
    {
        using (var buffer = image.LockBuffer(BitmapBufferAccessMode.Read))
        using (var view = buffer.CreateReference())
        using (var hash = SHA256.Create())
        {
            IntPtr address;
            uint size;
            ((IBytes)view).GetBuffer(out address, out size);
            var plane = buffer.GetPlaneDescription(0);
            byte[] row = new byte[image.PixelWidth * 4];
            if (plane.StartIndex != 0 || plane.Stride < row.Length || (long)plane.Stride * image.PixelHeight > size)
                throw new InvalidOperationException("Invalid OCR stride.");
            for (int y = 0; y < image.PixelHeight; ++y)
            {
                Marshal.Copy(address + y * plane.Stride, row, 0, row.Length);
                hash.TransformBlock(row, 0, row.Length, null, 0);
            }
            hash.TransformFinalBlock(row, 0, 0);
            return hash.Hash;
        }
    }

    internal static Reading ReadImage(SoftwareBitmap image, Rectangle area, string phrase)
    {
        if (image.PixelWidth != area.Width || image.PixelHeight != area.Height) throw new ArgumentException("Invalid image.");
        var result = Recognize(image);
        var labels = new List<Label>();
        var names = new List<string>();
        var query = Normalize(phrase);
        foreach (var line in result.Lines)
        {
            string name = line.Text.Trim();
            if (!SafeLabel(name)) continue;
            names.Add(name);
            if (Normalize(name).IndexOf(query, StringComparison.OrdinalIgnoreCase) < 0) continue;
            var box = Rectangle.Empty;
            foreach (var word in line.Words)
            {
                var r = word.BoundingRect;
                var part = Rectangle.FromLTRB((int)r.Left, (int)r.Top, (int)Math.Ceiling(r.Right), (int)Math.Ceiling(r.Bottom));
                box = box.IsEmpty ? part : Rectangle.Union(box, part);
            }
            // Do not promote a clipped fragment or truncated candidate to an actionable label.
            if (box.Width < 4 || box.Height < 4 || box.Left < 1 || box.Top < 1 || box.Right >= area.Width || box.Bottom >= area.Height) continue;
            labels.Add(new Label { name = name, Box = box, rect = new[] { area.X+box.X, area.Y+box.Y, box.Width, box.Height } });
            if (labels.Count > 24) throw new InvalidOperationException("Too many labels. Narrow the region or phrase.");
        }
        // Only a search can produce a click receipt. Do not retain unrelated OCR text.
        if (query.Length != 0)
            foreach (var label in labels)
                label.Ambiguous = names.Where(n => Reading.Confusable(n, label.name)).Skip(1).Any();
        return new Reading { Area = area, Phrase = phrase, Items = labels.ToArray(), Pixels = Digest(image) };
    }

    internal static Reading ReadRegion(Desktop.Target target, Rectangle area, string phrase, Action guard, Action<Reading> click = null)
    {
        guard();
        var bounds = Visible(target.Handle, area);
        if (!bounds.Contains(area) || (long)area.Width*area.Height*5 > (long)bounds.Width*bounds.Height*4)
            throw new InvalidOperationException("Use a smaller visible region inside the selected window.");
        using (var image = new SoftwareBitmap(BitmapPixelFormat.Bgra8, area.Width, area.Height, BitmapAlphaMode.Ignore))
        {
            Capture(image, area);
            var reading = ReadImage(image, area, phrase);
            guard();
            if (Visible(target.Handle, area) != bounds) throw new InvalidOperationException("Window changed during OCR.");
            VerifyLabel(image, area, new Rectangle(Point.Empty, area.Size));
            if (click != null) click(reading);
            return reading;
        }
    }

    internal static void ClickRegion(Desktop.Target target, Reading current, Rectangle box, Point pointer, OpenSky sky, Action guard)
    {
        var at = new Point(current.Area.X + box.X + box.Width/2, current.Area.Y + box.Y + box.Height/2);
        AtPoint(target.Handle, at, pointer, () => {
            guard();
            var node = UI.FromPoint(new System.Windows.Point(at.X, at.Y));
            if (node == null || node.Current.ProcessId != target.Owner || !node.Current.IsEnabled || node.Current.IsPassword ||
                node.Current.IsOffscreen || node.Current.ControlType == ControlType.Edit || node.Current.ControlType == ControlType.ComboBox)
                throw new InvalidOperationException("OCR target covered or protected.");
            using (var now = new SoftwareBitmap(BitmapPixelFormat.Bgra8, current.Area.Width, current.Area.Height, BitmapAlphaMode.Ignore))
            {
                Capture(now, current.Area);
                if (!Digest(now).SequenceEqual(current.Pixels)) throw new InvalidOperationException("Region changed on hover. No click sent.");
            }
            guard();
            CheckPoint(target.Handle, at, at);
            sky.Send("click", "click");
        });
    }
}

internal static partial class Desktop
{
    // Chromium's generated UIA IDs end in the positive counterpart of the
    // negative IA2 unique ID. Require the owning frame, never a page renderer.
    internal static bool ZeroFrameEdit(int role, int state, int children, int width, int height)
    {
        // ROLE_SYSTEM_TEXT and STATE_SYSTEM_READONLY, optionally COLLAPSED.
        return role == 42 && (state == 0x40 || state == 0x440) && children == 0 && width == 0 && height == 0;
    }

    internal static FrameLeaf FrameEdit(UI root, int pid, UI child, Rectangle area, string stage)
    {
        string failure = "unlocated_identity";
        try
        {
            var h = new IntPtr(root.Current.NativeWindowHandle);
            var id = child.GetRuntimeId();
            if (!WebId(id,true) || id[5] <= 0 || new IntPtr(id[1]) != h || GetAncestor(h,2) != h ||
                Pid(h) != pid || !WindowClass(h,"Chrome_WidgetWin_1")) throw new InvalidOperationException();
            failure = "unlocated_editor";
            var info = child.Current;
            if (info.ProcessId != pid || info.FrameworkId != "Chrome" || info.ControlType != ControlType.Edit ||
                info.NativeWindowHandle != 0 || !info.BoundingRectangle.IsEmpty ||
                !Object.Equals(child.GetCurrentPropertyValue(UI.IsPasswordProperty,true),false) ||
                !Object.Equals(child.GetCurrentPropertyValue(UI.IsKeyboardFocusableProperty,true),false) ||
                !Object.Equals(child.GetCurrentPropertyValue(UI.HasKeyboardFocusProperty,true),false) ||
                !Object.Equals(child.GetCurrentPropertyValue(ValuePattern.IsReadOnlyProperty,true),true) ||
                TreeWalker.RawViewWalker.GetFirstChild(child) != null) throw new InvalidOperationException();
            failure = "unlocated_ancestor";
            var cache = new CacheRequest { TreeFilter = Automation.RawViewCondition };
            foreach (var property in new[] { UI.ControlTypeProperty, UI.ProcessIdProperty, UI.IsPasswordProperty,
                UI.FrameworkIdProperty, UI.BoundingRectangleProperty }) cache.Add(property);
            var node = child;
            for (int depth = 0; ; ++depth)
            {
                node = TreeWalker.RawViewWalker.GetParent(node,cache);
                if (node == null || depth >= 24) throw new InvalidOperationException();
                if (depth > 0 && node.Equals(root)) break;
                var parent = node.Cached;
                var rid = node.GetRuntimeId();
                if (parent.ProcessId != pid || parent.IsPassword || parent.FrameworkId != "Chrome" ||
                    !WebId(rid,true) || rid[1] != id[1] || (depth == 0 && !parent.BoundingRectangle.IsEmpty) ||
                    (parent.ControlType != ControlType.Pane && parent.ControlType != ControlType.Group &&
                     parent.ControlType != ControlType.ToolBar)) throw new InvalidOperationException();
            }
            failure = "unlocated_text";
            var text = (TextPattern)child.GetCurrentPattern(TextPattern.Pattern);
            if (text.GetVisibleRanges().Length != 0 || text.DocumentRange.GetBoundingRectangles().Length != 0)
                throw new InvalidOperationException();
            failure = "unlocated_native";
            var iid = typeof(Acc).GUID;
            Acc client;
            if (AccessibleObjectFromWindow(h,unchecked((uint)-4),ref iid,out client) != 0 || client == null)
                throw new InvalidOperationException();
            var native = client.get_accChild(-id[5]) as Acc;
            IntPtr owner;
            if (native == null || AccessibleEditor.NativeIdentity(native,out owner) != -id[5] || owner != h)
                throw new InvalidOperationException();
            int x,y,w,height;
            native.accLocation(out x,out y,out w,out height,0);
            int state = (int)native.get_accState(0);
            if (!ZeroFrameEdit((int)native.get_accRole(0),state,native.accChildCount,w,height) ||
                area.Contains(x,y) || Pid(h) != pid || !id.SequenceEqual(child.GetRuntimeId()))
                throw new InvalidOperationException();
            return Tuple.Create(id[5],x,y,state);
        }
        catch (Exception) { throw new Vision.PointException(failure, stage); }
    }

    [DllImport("kernel32.dll")] static extern void SetLastError(uint error);
    [DllImport("user32.dll")] static extern bool GetLayeredWindowAttributes(IntPtr h, out uint key, out byte alpha, out uint flags);

    internal static string CropStyle(IntPtr h)
    {
        SetLastError(0);
        int flags = WindowStyle(h, -20);
        if (flags == 0 && Marshal.GetLastWin32Error() != 0) return "style_unavailable";
        if ((flags & 0x20) != 0) return "transparent";
        if ((flags & 0x80000) == 0) return "opaque";
        byte alpha;
        uint key, mode;
        if (!GetLayeredWindowAttributes(h, out key, out alpha, out mode)) return "layered_unverified";
        if ((mode & 1) != 0) return "layered_color_key";
        if (mode != 2) return "layered_unverified";
        return alpha == 255 ? "layered_opaque" : "layered_alpha";
    }

    internal static Rectangle CropBounds(int[] rect, Vision.Frame frame, bool preview = false)
    {
        if (preview)
        {
            if (rect != null) throw new ArgumentException("Use preview alone without rect.");
            rect = frame.client;
            if (rect == null || rect[2] > 4096 || rect[3] > 4096 || (long)rect[2]*rect[3] > 8388608)
                throw new InvalidOperationException("Preview unavailable or too large. Choose a smaller crop.");
        }
        if (rect == null || rect.Length != 4 || rect[2] < 24 || rect[3] < 16 ||
            (!preview && (rect[2] > 1280 || rect[3] > 720 || rect[2]*rect[3] > 400000)) ||
            rect[0] > Int32.MaxValue-rect[2] || rect[1] > Int32.MaxValue-rect[3])
            throw new ArgumentException("Use rect [screenX,screenY,width,height], 24x16 to 1280x720, up to 400000 pixels.");
        var area = new Rectangle(rect[0],rect[1],rect[2],rect[3]);
        if (frame.dpi == 0 || frame.client == null || frame.monitor == null || new[] { frame.client, frame.monitor }.Any(b =>
            !new Rectangle(b[0],b[1],b[2],b[3]).Contains(area)))
            throw new InvalidOperationException("Crop outside the window client or its monitor. Check status.display.");
        return area;
    }

    // A focus flag or a Document in the browser's tree can belong to an
    // inactive tab. Use the native surface under the client center. Never
    // expose HWNDs, tab names, URLs or other applications in diagnostics.
    internal sealed class RendererView
    {
        internal IntPtr Handle;
        internal Rectangle Area;
        public int visible, hidden, disabled, hiddenByParent;
        public string reason, sessionDisplay;
        public int[] rect { get { return Handle == IntPtr.Zero ? null : new[] { Area.X,Area.Y,Area.Width,Area.Height }; } }
    }

    internal static RendererView CurrentView(Target target, Rectangle client)
    {
        var view = new RendererView();
        var center = new Point(client.Left+client.Width/2,client.Top+client.Height/2);
        string mismatch = null;
        EnumChildWindows(target.Handle,(h,unused)=>{
            if (Pid(h) != target.Owner || !WindowClass(h,"Chrome_RenderWidgetHostHWND") || GetAncestor(h,2) != target.Handle) return true;
            if (!IsWindowVisible(h))
            {
                view.hidden++;
                if ((WindowStyle(h,-16) & 0x10000000) != 0) view.hiddenByParent++; // WS_VISIBLE on the child itself
                return true;
            }
            if (!IsWindowEnabled(h)) { view.disabled++; return true; }
            view.visible++;
            var area = Vision.ChildIntersection(h,client) ?? Rectangle.Empty;
            if (area.Width < 24 || area.Height < 16 || !area.Contains(center)) return true;
            var hit = Vision.ChildPoint(target.Handle,h,center);
            if (hit != "self") { mismatch = "center_" + hit; return true; }
            int cloak;
            if (DwmGetWindowAttribute(h,14,out cloak,4) != 0 || cloak != 0)
            { mismatch = "renderer_cloaked_or_unknown"; return true; }
            if (view.Handle != IntPtr.Zero) { view.Handle = IntPtr.Zero; mismatch = "renderer_changed"; return false; }
            view.Handle = h;
            view.Area = area;
            return true;
        },IntPtr.Zero);
        view.reason = view.Handle != IntPtr.Zero ? "renderer_hit" : mismatch ?? (view.visible > 0 ? "center_outside_renderer" :
            view.disabled > 0 ? "renderer_disabled" : view.hidden > 0 ? "renderer_hidden" : "no_renderer");
        return view;
    }

    // Keep the original cropVisible policy. Never widen a missing page to the browser frame.
    internal static Rectangle PreviewArea(Target target, Rectangle client)
    {
        if (!CropChild(target,client)) return client;
        var view = CurrentView(target,client);
        if (view.Handle == IntPtr.Zero) throw new Vision.PointException(view.reason,"preview");
        return view.Area;
    }

    internal static string CropState(WindowState state, uint? input, bool held)
    {
        if (state.unlocked != true) return state.unlocked == false ? "locked" : "desktop_unavailable";
        if (state.foreground != true) return state.foreground == false ? "not_foreground" : "window_changed";
        if (state.minimized != false) return "minimized";
        if (!state.idleSeconds.HasValue) return "idle_unavailable";
        if (held) return "input_held";
        return input.HasValue && input.Value != state.last ? "input_changed" : null;
    }

    internal static bool CropChild(Target target, Rectangle area)
    {
        bool foreign = false;
        EnumChildWindows(target.Handle, (h, unused) => {
            foreign = IsWindowVisible(h) && Pid(h) != target.Owner && Vision.IntersectsWindow(h, area);
            return !foreign;
        }, IntPtr.Zero);
        return foreign;
    }

    // Even a same-image direct child remains foreign to CropChild.
    // Never call Relation here: its picker-specific uniqueness test can scan
    // unrelated top-level windows. Reuse its lifetime and parent checks only.
    internal sealed class ChildProcessEvidence
    {
        public bool sameProcess;
        public bool? sameSession, sameImage, sameStart, newer, childOfTarget, targetChildOfProcess;
        internal long Started;
        internal bool DirectChild { get { return !sameProcess && sameSession == true && sameImage == true &&
            sameStart == false && newer == true && childOfTarget == true && targetChildOfProcess == false && Started > 0; } }
    }

    internal static ChildProcessEvidence CropProcessInfo(Target target, int pid)
    {
        var result = new ChildProcessEvidence { sameProcess = target.Owner == pid };
        int session;
        if (pid <= 0 || !ProcessIdToSessionId(pid, out session)) return result;
        result.sameSession = session == SessionId;
        if (session != SessionId) return result;
        var first = new System.Text.StringBuilder(2048);
        var second = new System.Text.StringBuilder(2048);
        long started = OwnerStart(pid, null, second);
        if (started <= 0 || target.Started <= 0 || OwnerStart(target.Owner, null, first) != target.Started) return result;
        var candidate = new Target { Owner = pid, Started = started };
        var direct = ParentOf(target, candidate);
        var reverse = ParentOf(candidate, target);
        if (OwnerStart(pid) != started || OwnerStart(target.Owner) != target.Started) return result;
        result.Started = started;
        result.sameImage = String.Equals(first.ToString(), second.ToString(), StringComparison.OrdinalIgnoreCase);
        result.sameStart = started == target.Started;
        result.newer = started > target.Started;
        result.childOfTarget = direct;
        result.targetChildOfProcess = reverse;
        return result;
    }

    // GetAncestor(GA_PARENT) follows physical parents, not popup owners.
    static string CropParentChain(Target target, IntPtr h, int pid)
    {
        if (GetAncestor(h, 2) != target.Handle) return "root_mismatch";
        bool mixed = false;
        for (int i = 0; i < 32; ++i)
        {
            if ((WindowStyle(h, -16) & 0x40000000) == 0) return "not_child_or_unavailable";
            h = GetAncestor(h, 1);
            if (h == target.Handle) return mixed ? "other_process_in_chain" : i == 0 ? "direct" : "nested";
            int parent = Pid(h);
            if (h == IntPtr.Zero || parent <= 0) return "unavailable";
            if (parent != pid && parent != target.Owner) mixed = true;
        }
        return "depth_limit";
    }

    internal sealed class CropChildren
    {
        public bool incomplete, hidden, foreignHit, uniqueForeign, rendererHit, d3dCandidate;
        public int hiddenRenderers;
        public readonly List<object> intersections = new List<object>();
        // Only relation flags and clipped rectangles are serialized.
        internal IntPtr Surface, Renderer, Root;
        internal uint Thread;
        internal int Process;
        internal int Style;
        internal long Started, RootStarted;
        internal Rectangle Client, Area;

        internal bool IsSurfaceLeaf(UI child)
        {
            var cached = child.Cached;
            if (!d3dCandidate || cached.ProcessId != Process || cached.ControlType != ControlType.Pane ||
                cached.IsPassword || cached.IsKeyboardFocusable || (bool)child.GetCachedPropertyValue(UI.IsValuePatternAvailableProperty) ||
                cached.BoundingRectangle != new Rect(Client.X, Client.Y, Client.Width, Client.Height)) return false;
            var current = child.Current;
            return new IntPtr(current.NativeWindowHandle) == Surface && current.ProcessId == Process &&
                current.ControlType == ControlType.Pane && current.FrameworkId == "Win32" && current.ClassName == "Intermediate D3D Window" &&
                !current.IsEnabled && !current.IsKeyboardFocusable && !current.HasKeyboardFocus && !current.IsPassword &&
                current.BoundingRectangle == cached.BoundingRectangle && String.IsNullOrEmpty(current.Name) &&
                !(bool)child.GetCurrentPropertyValue(UI.IsTextPatternAvailableProperty) &&
                TreeWalker.RawViewWalker.GetFirstChild(child) == null;
        }

        internal bool SameSurface(CropChildren current)
        {
            return d3dCandidate && current != null && current.d3dCandidate &&
                Root == current.Root && RootStarted == current.RootStarted && Renderer == current.Renderer &&
                Surface == current.Surface && Process == current.Process && Started == current.Started &&
                Thread == current.Thread && Style == current.Style && Client == current.Client && Area == current.Area;
        }
    }

    // Chromium ui/gl/child_window_win.cc creates this disabled, input-transparent
    // surface. RenderingWindowManager reparents it at HWND_BOTTOM. The class or
    // transparent flag alone says nothing about which process paints the pixels.
    static object CheckD3D(Target target, IntPtr h, int pid, ChildProcessEvidence process, bool? cloaked,
        string chain, string center, bool sampledHit, CropChildren result)
    {
        int current;
        uint thread = GetWindowThreadProcessId(h, out current);
        var gui = new GuiThreadInfo { size = Marshal.SizeOf(typeof(GuiThreadInfo)) };
        bool threadKnown = thread != 0 && current == pid && GetGUIThreadInfo(thread, ref gui);
        bool inactive = threadKnown && gui.focus != h && gui.active != h && gui.caret != h &&
            gui.capture == IntPtr.Zero && gui.menu == IntPtr.Zero && gui.move == IntPtr.Zero;
        bool widget = WindowClass(target.Handle, "Chrome_WidgetWin_1");
        bool classMatch = WindowClass(h, "Intermediate D3D Window");
        int style = WindowStyle(h, -16);
        // Chromium uses CHILD | DISABLED | VISIBLE. Edge also clips siblings.
        bool clipSiblings = (style & 0x04000000) != 0;
        bool styleMatch = style == 0x58000000 || style == 0x5c000000;
        bool exStyleMatch = WindowStyle(h, -20) == 0x280024; // NOREDIRECTIONBITMAP | LAYERED | TRANSPARENT | NOPARENTNOTIFY
        bool disabled = !IsWindowEnabled(h);
        bool bottom = GetWindow(h, 1) == h; // GW_HWNDLAST among sibling windows
        bool leaf = GetWindow(h, 5) == IntPtr.Zero; // GW_CHILD
        bool fillsClient = !result.Client.IsEmpty && Vision.FillsClient(h, result.Client);
        if (widget && classMatch && styleMatch && exStyleMatch && disabled && bottom && leaf && inactive && fillsClient &&
            chain == "direct" && process.DirectChild && cloaked == false && center == "other_child" && !sampledHit &&
            Pid(target.Handle) == target.Owner && GetAncestor(h, 1) == target.Handle && GetAncestor(h, 2) == target.Handle)
        {
            result.Surface = h;
            result.Style = style;
            result.Thread = thread;
            result.Process = pid;
            result.Started = process.Started;
        }
        return new { widget, classMatch, styleMatch, clipSiblings, exStyleMatch, disabled, bottom, leaf, threadKnown, inactive, fillsClient };
    }

    // No UIA, child titles, pixels or window messages. WindowFromPoint is
    // sampled inside the clipped box; the samples cannot prove full visibility.
    internal static CropChildren CropChildInfo(Target target, Rectangle area)
    {
        var processes = new Dictionary<int,ChildProcessEvidence>();
        var result = new CropChildren { Root = target.Handle, RootStarted = target.Started, Area = area };
        var frame = Vision.Geometry(target.Handle);
        if (frame.client != null)
            result.Client = new Rectangle(frame.client[0], frame.client[1], frame.client[2], frame.client[3]);
        int foreign = 0, renderers = 0;
        EnumChildWindows(target.Handle, (h, unused) => {
            var clipped = Vision.ChildIntersection(h, area);
            if (!clipped.HasValue) { result.incomplete = true; return true; }
            var r = clipped.Value;
            if (r.Width <= 0 || r.Height <= 0) return true;
            if (!IsWindowVisible(h))
            {
                result.hidden = true;
                if (Pid(h) == target.Owner && WindowClass(h,"Chrome_RenderWidgetHostHWND") && GetAncestor(h,2) == target.Handle)
                    result.hiddenRenderers++;
                return true;
            }
            if (result.intersections.Count == 32) { result.incomplete = true; return false; }
            int pid = Pid(h), cloak;
            if (pid <= 0) { result.incomplete = true; return true; }
            ChildProcessEvidence process;
            if (!processes.TryGetValue(pid, out process)) processes.Add(pid, process = CropProcessInfo(target, pid));
            bool? cloaked = DwmGetWindowAttribute(h, 14, out cloak, 4) == 0 ? cloak != 0 : (bool?)null;
            var parent = GetAncestor(h, 1);
            var chain = CropParentChain(target, h, pid);
            var style = CropStyle(h);
            bool renderer = WindowClass(h, "Chrome_RenderWidgetHostHWND");
            var center = Vision.ChildPoint(target.Handle, h, new Point(r.X+r.Width/2, r.Y+r.Height/2));
            bool sampledHit = center == "self" || center == "descendant";
            if (!sampledHit)
                foreach (var p in new[] { r.Location, new Point(r.Right-1,r.Top), new Point(r.Left,r.Bottom-1), new Point(r.Right-1,r.Bottom-1) })
                {
                    var at = Vision.ChildPoint(target.Handle, h, p);
                    if (at == "self" || at == "descendant") { sampledHit = true; break; }
                }
            object d3d = null;
            if (!process.sameProcess)
            {
                ++foreign;
                if (sampledHit) result.foreignHit = true;
                d3d = CheckD3D(target,h,pid,process,cloaked,chain,center,sampledHit,result);
            }
            else if (renderer && r == area && center == "self" && cloaked == false && IsWindowEnabled(h) &&
                (chain == "direct" || chain == "nested"))
            {
                ++renderers;
                result.Renderer = h;
            }
            if (Pid(h) != pid || GetAncestor(h, 1) != parent || GetAncestor(h, 2) != target.Handle ||
                !IsWindowVisible(h) || Vision.ChildIntersection(h,area) != r)
            { result.incomplete = true; return true; }
            result.intersections.Add(new { rect = new[] { r.X,r.Y,r.Width,r.Height }, chain, process, cloaked, style,
                renderer, center, sampledHit, d3d });
            return true;
        }, IntPtr.Zero);
        result.uniqueForeign = !result.incomplete && foreign == 1;
        result.rendererHit = !result.incomplete && renderers == 1;
        result.d3dCandidate = result.uniqueForeign && !result.foreignHit && result.rendererHit &&
            result.Surface != IntPtr.Zero && result.Client.Contains(area);
        return result;
    }

    static object Crop(Target target, Step step, int[] rect, Vision.Reading binding = null, Action rebind = null)
    {
        if (step.id != null || step.name != null || step.key != null || step.type != null || step.control != null ||
            step.row != null || step.expect != null || step.waitMs != null || step.limit != null || step.offset != null ||
            step.minIdleSeconds != null || step.text != null || step.snapshot != null)
            throw new ArgumentException("Use cropInfo, crop or cropVisible alone with a top-level rect.");
        var start = Sample(target, 60);
        var failure = CropState(start, null, InputHeld());
        if (failure != null) throw new Vision.PointException(failure, "crop_start");
        var frame = Vision.Geometry(target.Handle);
        bool preview = step.op == "preview", render = step.op == "cropVisible" || preview || binding != null;
        var client = CropBounds(rect, frame, preview);
        var area = preview ? PreviewArea(target,client) : client;
        var style = CropStyle(target.Handle);
        var hits = new List<Vision.Obstruction>();
        var coverage = Vision.Cover(target.Handle, area, hits);
        var visible = Vision.Uncovered(area, hits.Select(h => h.Box));
        var center = Vision.PointOwner(target.Handle, new Point(area.X+area.Width/2,area.Y+area.Height/2));
        string policy = Vision.CapturePolicy(target.Handle);
        bool child = CropChild(target, area);
        var surface = child && render ? CropChildInfo(target, area) : null;
        var reason = style != "opaque" && style != "layered_opaque" ? style :
            child && (surface == null || !surface.d3dCandidate) ? "foreign_child" :
            !preview && (long)area.Width*area.Height*5 > (long)frame.client[2]*frame.client[3]*4 ? "crop_too_large" :
            policy ?? coverage ?? Vision.CheckVisibleParts(target.Handle, visible);
        Action guard = () => {
            var changed = CropState(Sample(target, 60), start.last, InputHeld());
            if (changed != null) throw new Vision.PointException(changed, "crop_guard");
            string diff = Vision.Geometry(target.Handle).Diff(frame);
            if (diff != "stable") throw new Vision.PointException(diff, "crop_display");
            var other = new List<Vision.Obstruction>();
            if (Pid(target.Handle) != target.Owner) throw new Vision.PointException("owner_mismatch", "crop_guard");
            if (CropStyle(target.Handle) != style) throw new Vision.PointException("style_changed", "crop_guard");
            if (Vision.CapturePolicy(target.Handle) != policy) throw new Vision.PointException("policy_changed", "crop_guard");
            if (preview && PreviewArea(target,client) != area) throw new Vision.PointException("renderer_changed","preview");
            if (surface != null ? !surface.SameSurface(CropChildInfo(target, area)) : CropChild(target, area) != child)
                throw new Vision.PointException("child_changed", "crop_guard");
            if (Vision.Cover(target.Handle, area, other) != coverage ||
                other.Count != hits.Count || other.Where((o,i) => o.Box != hits[i].Box || o.relation != hits[i].relation).Any())
                throw new Vision.PointException("coverage_changed", "crop_guard");
        };
        if (step.op == "cropInfo")
        {
            guard();
            var childInfo = CropChildInfo(target, area);
            guard();
            return new { readOnly = true, style, center = center ?? "target", coverage = coverage ?? "complete",
                intersections = hits, foreignChild = child, childInfo, capturePolicy = policy ?? "allowed",
                reason = reason ?? (hits.Count == 0 ? "clear" : "partly_covered") };
        }
        if (reason != null) throw new Vision.PointException(reason, "crop_policy");
        if ((step.op == "crop" || binding != null) && hits.Count != 0) throw new Vision.PointException(hits[0].relation, "crop_covered");
        return Vision.ReadCrop(target, area, frame, guard, visible, style == "layered_opaque" || render,
            surface, render, preview, binding, rebind);
    }

    // Rect is a search area, never a destination. An unnamed img may be absent
    // from UIA even when Chromium exposes its real graphic leaf to MSAA/IA2.
    internal sealed class ImageBinding
    {
        internal Vision.Frame Frame;
        internal Point Pointer, CenterPoint;
        internal IntPtr Renderer;
        internal Rect Box, Scope;
        internal int Graphic, Container;
        internal int[] Labels;
        internal bool Dialog;

        internal void Verify(ImageBinding fresh)
        {
            if (fresh.Frame.Diff(Frame) != "stable" || Pointer != fresh.Pointer || Renderer != fresh.Renderer ||
                Graphic != fresh.Graphic || Box != fresh.Box || Container != fresh.Container || Scope != fresh.Scope ||
                Dialog != fresh.Dialog || !Labels.SequenceEqual(fresh.Labels))
                throw new Vision.PointException("binding_changed","image");
        }
    }

    // Walk only the selected leaf's native ancestors. Never cross a dialog,
    // button, link, editable region, frame or document to find a common owner.
    static Dictionary<int,Rect> ImageParents(Acc leaf, IntPtr renderer, out int dialog)
    {
        dialog = 0;
        var parents = new Dictionary<int,Rect>();
        var node = leaf;
        for (int depth=0; depth<24; ++depth)
        {
            int flags;
            IntPtr owner;
            int id = AccessibleEditor.NativeIdentity(node,out owner);
            int role = (int)node.get_accRole(0);
            int state = (int)node.get_accState(0);
            if (owner != renderer || NativeStateFailure(state) != null || (state & 0x400000) != 0 ||
                Service<Node2>(node).States(out flags) != 0 || (flags & 8) != 0)
                throw new Vision.PointException("unsafe_ancestor","image");
            if (depth != 0)
            {
                if (role == 15) return parents; // document is never a usable scope
                if (role != 18 && role != 20 && role != 16 && role != 10)
                    throw new Vision.PointException("interactive_or_unknown_parent","image");
                parents.Add(id,Location(node));
                if (role == 18) { dialog = id; return parents; }
            }
            node = node.accParent as Acc;
            if (node == null) break;
        }
        throw new Vision.PointException("unbound_ancestor","image");
    }

    static Acc ImageHit(Target target, Point at, ImageBinding proof, Rows.Cell label, out int id)
    {
        var reason = Vision.PointOwner(target.Handle,at);
        if (reason != null) throw new Vision.PointException(reason,"image_point");
        var node = ScreenObject(at);
        if (node == null) throw new Vision.PointException("no_native_hit","image");
        IntPtr renderer;
        id = AccessibleEditor.NativeIdentity(node,out renderer);
        var failure = NativeWindowFailure(target.Handle,target.Owner,renderer);
        if (failure != null || (proof.Renderer != IntPtr.Zero && proof.Renderer != renderer) ||
            Vision.ChildPoint(target.Handle,renderer,at) != "self")
            throw new Vision.PointException(failure ?? "renderer_mismatch","image");
        proof.Renderer = renderer;
        Acc doc;
        RendererAt(target.Handle,target.Owner,at,out doc,null,renderer);
        var inside = doc.accHitTest(at.X,at.Y) as Acc;
        IntPtr owner;
        int role = label == null ? 40 : 41; // GRAPHIC or STATICTEXT, never a generic clickable element
        if (inside == null || AccessibleEditor.NativeIdentity(inside,out owner) != id || owner != renderer ||
            (int)inside.get_accRole(0) != role || (int)node.get_accRole(0) != role ||
            NativeStateFailure((int)inside.get_accState(0)) != null || NativeStateFailure((int)node.get_accState(0)) != null ||
            Location(inside) != Location(node) || !Location(node).Contains(at.X,at.Y))
            throw new Vision.PointException(label == null ? "graphic_unverified" : "label_unverified","image");
        if (Vision.ChildPoint(target.Handle,renderer,at) != "self") throw new Vision.PointException("renderer_changed","image_uia");
        var hit = UI.FromPoint(new System.Windows.Point(at.X,at.Y));
        if (hit == null || UiaHitFailure(hit.Current,target.Owner) != null || !hit.Current.BoundingRectangle.Contains(at.X,at.Y))
            throw new Vision.PointException("uia_mismatch","image");
        var info = hit.Current;
        var type = info.ControlType;
        if (label == null)
        {
            // alt='' may give the enclosing container in UIA. It cannot establish
            // identity by itself. The two native probes above must agree.
            if (node.accChildCount != 0 || Rows.Sensitive.IsMatch(node.get_accName(0) ?? "") ||
                Rows.Sensitive.IsMatch(info.Name ?? "") || Rows.Sensitive.IsMatch(info.AutomationId ?? "") ||
                (type == ControlType.Image ? info.BoundingRectangle != Location(node) :
                    (type != ControlType.Group && type != ControlType.Custom && type != ControlType.Document && type != ControlType.Window) ||
                    !info.BoundingRectangle.Contains(Location(node))) ||
                (type != ControlType.Document && type != ControlType.Window && (info.IsKeyboardFocusable ||
                    (bool)hit.GetCurrentPropertyValue(UI.IsValuePatternAvailableProperty))))
                throw new Vision.PointException("uia_graphic_mismatch","image");
            var runtime = hit.GetRuntimeId();
            if ((WebId(runtime,true) || WebId(runtime,false)) && new IntPtr(runtime[1]) != renderer)
                throw new Vision.PointException("uia_renderer_mismatch","image");
        }
        else
        {
            if (type != ControlType.Text || info.Name != label.Name || info.BoundingRectangle != label.Original ||
                Location(node) != label.Original || node.get_accName(0) != label.Name || inside.get_accName(0) != label.Name ||
                (MatchHit(target.Owner,label,hit) == null &&
                    ProxyPoint(target.Handle,target.Owner,label,hit,false,new Diagnostic(),node) == null))
                throw new Vision.PointException("anchor_mismatch","image");
        }
        return node;
    }

    internal static ImageBinding BindImage(Target target, Rows live, RegionAnchor[] anchors, Rectangle area, Point pointer)
    {
        if (anchors == null || anchors.Length < 1 || anchors.Length > 2 || area.Width > 640 || area.Height > 400)
            throw new ArgumentException("Use a small image crop, one unique Text above and optional unique Text below.");
        var labels = anchors.Select(a=>live.ImageAnchor(a,area)).ToArray();
        var first = labels[0].Bounds;
        if (first.Bottom > area.Top || area.Top-first.Bottom > 160 ||
            (labels.Length == 2 && (labels[1].Bounds.Top < area.Bottom || labels[1].Bounds.Top-area.Bottom > 240)))
            throw new Vision.PointException("anchors_not_bracketing","image");
        var proof = new ImageBinding { Pointer=pointer, Frame=Vision.Geometry(target.Handle), Labels=new int[labels.Length] };
        var bounds = new Rect(area.X,area.Y,area.Width,area.Height);
        var covered = Vision.Cover(target.Handle,area);
        if (covered != null) throw new Vision.PointException(covered,"image");
        var probe = new Point(area.X+area.Width/2,area.Y+area.Height/2);
        var image = ImageHit(target,probe,proof,null,out proof.Graphic);
        proof.Box = Location(image);
        if (!bounds.Contains(proof.Box) || proof.Box.Width < 4 || proof.Box.Height < 4 ||
            proof.Box.Width*2 < area.Width || proof.Box.Height*5 < area.Height)
            throw new Vision.PointException("fit_crop_to_graphic","image");
        proof.CenterPoint = new Point((int)(proof.Box.Left+proof.Box.Width/2),(int)(proof.Box.Top+proof.Box.Height/2));
        if (proof.CenterPoint != probe)
        {
            int id;
            var center = ImageHit(target,proof.CenterPoint,proof,null,out id);
            if (id != proof.Graphic || Location(center) != proof.Box) throw new Vision.PointException("center_mismatch","image");
        }
        int dialog;
        var parents = ImageParents(image,proof.Renderer,out dialog);
        proof.Dialog = dialog != 0;
        if (!proof.Dialog && labels.Length != 2) throw new Vision.PointException("need_lower_anchor","image");
        for (int i=0; i<labels.Length; i++)
        {
            var label = labels[i];
            var r = label.Bounds;
            covered = Vision.Cover(target.Handle,Rectangle.FromLTRB((int)r.Left,(int)r.Top,(int)Math.Ceiling(r.Right),(int)Math.Ceiling(r.Bottom)));
            if (covered != null) throw new Vision.PointException(covered,"image_anchor");
            var text = ImageHit(target,Center(label),proof,label,out proof.Labels[i]);
            int other;
            var chain = ImageParents(text,proof.Renderer,out other);
            if (dialog != other) throw new Vision.PointException("different_dialog","image");
            bounds.Union(r);
            foreach (int key in parents.Keys.ToArray())
                if (!chain.ContainsKey(key) || chain[key] != parents[key] || !parents[key].Contains(bounds)) parents.Remove(key);
        }
        if (dialog != 0 && parents.ContainsKey(dialog)) proof.Container = dialog;
        if (dialog == 0)
        {
            // A whole-page wrapper cannot stand in for a custom dialog.
            var size = proof.Frame.client;
            if (size == null) throw new Vision.PointException("display_unknown","image");
            var scopes = parents.Where(p=>p.Value.Width*p.Value.Height < (double)size[2]*size[3]*0.8)
                .OrderBy(p=>p.Value.Width*p.Value.Height).ToArray();
            if (scopes.Length != 0) proof.Container = scopes[0].Key;
        }
        if (proof.Container == 0) throw new Vision.PointException("no_shared_container","image");
        proof.Scope = parents[proof.Container];
        return proof;
    }

    internal static void SendImage(Target target, ImageBinding proof)
    {
        if (Vision.ChildPoint(target.Handle,proof.Renderer,proof.CenterPoint) != "self" ||
            NativeWindowFailure(target.Handle,target.Owner,proof.Renderer) != null)
            throw new Vision.PointException("renderer_changed","image_send");
        SendWebPointer(target.Handle,target.Owner,proof.Renderer,proof.CenterPoint,true);
    }

    static object ImageOperation(Target target, Step step, Request request, Rows previous, out Rows next)
    {
        next = null;
        bool click = step.op == "clickImage";
        if (step.id != null || step.name != null || step.key != null || step.type != null || step.control != null || step.row != null ||
            step.expect != null || step.waitMs != null || step.limit != null || step.offset != null || step.minIdleSeconds != null || step.text != null ||
            (click ? previous == null || step.snapshot == null || request.rect != null || request.region != null :
                step.snapshot != null || request.region == null || request.rect == null))
            throw new ArgumentException("Use imageInfo with rect and region, then clickImage with only its snapshot.");
        var receipt = click ? previous.TakeRegion(target.Token,step.snapshot,true) : new Vision.Reading {
            Area=CropBounds(request.rect,Vision.Geometry(target.Handle)), Anchors=request.region };
        uint last = RequireIdle(Sample(target,60),InputHeld(),click ? (uint?)receipt.Input : null);
        var pointer = Vision.Pointer();
        Action guard = () => {
            if (click && !previous.Matches(target.Token,step.snapshot)) throw new Vision.PointException("expired","image");
            RequireIdle(Sample(target,60),InputHeld(),last);
            if (!IsWindowEnabled(target.Handle) || pointer != Vision.Pointer()) throw new Vision.PointException("window_or_input_changed","image");
        };
        var live = Rows.Capture(UI.FromHandle(target.Handle),target.Owner,target.Token,true,imageView:true);
        Action bind = () => {
            guard();
            var current = BindImage(target,live,receipt.Anchors,receipt.Area,pointer);
            if (receipt.Image == null) receipt.Image = current;
            else receipt.Image.Verify(current);
        };
        bind();
        var area = receipt.Area;
        var crop = Crop(target,new Step { op="cropVisible" },new[] {area.X,area.Y,area.Width,area.Height},receipt,bind);
        guard();
        var proof = receipt.Image;
        if (proof.Frame.Diff(Vision.Geometry(target.Handle)) != "stable") throw new Vision.PointException("display_changed","image");
        if (click)
        {
            Vision.CheckPoint(target.Handle,proof.CenterPoint,proof.Pointer,"image_send");
            SendImage(target,proof);
            return new { sent=step.op, count=1, verified=false, needsFreshRows=true };
        }
        receipt.Input = last;
        string snapshot;
        next = Rows.RegionReceipt(target.Token,receipt,out snapshot);
        var r = proof.Box;
        return new { readOnly=true, verified=true, snapshot, crop, binding=proof.Dialog ? "dialog" : "bounded_container",
            imageRect=new[] { r.X,r.Y,r.Width,r.Height } };
    }

    static object RegionOperation(Target target, Step step, RegionAnchor[] anchors, Rows previous, OpenSky sky, out Rows next)
    {
        next = null;
        bool click = step.op == "clickRegionText";
        if (step.id != null || step.name != null || step.key != null || step.type != null || step.control != null || step.row != null ||
            step.expect != null || step.waitMs != null || step.limit != null || step.offset != null || step.minIdleSeconds != null ||
            String.IsNullOrWhiteSpace(step.text) || !Vision.SafeLabel(step.text) || Vision.Normalize(step.text).Length < 2 ||
            (click ? previous == null || step.snapshot == null : step.snapshot != null))
            throw new ArgumentException("Search a bounded region by phrase, then use its snapshot and exact label to click.");
        var receipt = click ? previous.TakeRegion(target.Token, step.snapshot) : null;
        if (click) { receipt.Unique(step.text); anchors = receipt.Anchors; sky.Prepare(); }
        uint last = RequireIdle(Sample(target, 60), InputHeld(), click ? (uint?)receipt.Input : null);
        var pointer = Vision.Pointer();
        var live = Rows.Capture(UI.FromHandle(target.Handle), target.Owner, target.Token, true, imageView: true);
        var area = live.RegionBounds(anchors, target.Owner);
        Action guard = () => {
            if (click && !previous.Matches(target.Token, step.snapshot)) throw new InvalidOperationException("Region expired.");
            if (live.RegionBounds(anchors, target.Owner) != area) throw new InvalidOperationException("Region moved.");
            RequireIdle(Sample(target, 60), InputHeld(), last);
        };
        Action visible = () => {
            foreach (var anchor in anchors)
            {
                var cell = live.Anchor(anchor);
                CheckHit(target, cell, Center(cell), pointer);
            }
            guard();
        };
        if (click)
        {
            Vision.ReadRegion(target, area, receipt.Phrase, visible, fresh =>
                Vision.ClickRegion(target, fresh, receipt.Recheck(fresh, step.text), pointer, sky, guard));
            return new { sent = step.op, via = "OpenSky", count = 1, verified = false };
        }
        var result = Vision.ReadRegion(target, area, step.text, visible);
        result.Anchors = anchors;
        result.Input = last;
        string snapshot;
        next = Rows.RegionReceipt(target.Token, result, out snapshot);
        return new { readOnly = true, snapshot, items = result.Items, rect = new[] { area.Left, area.Top, area.Width, area.Height } };
    }
}
