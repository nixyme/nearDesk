// Test-only WPF provider on the RowTest desktop. Two identically named editors
// expose Text children, a newline Custom parent, no AutomationId and a ValuePattern.
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Linq;
using System.Threading;
using System.Web.Script.Serialization;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Automation.Peers;
using System.Windows.Automation.Provider;
using System.Windows.Controls;
using System.Windows.Interop;
using UI = System.Windows.Automation.AutomationElement;

internal static class DraftFixture
{
    sealed class Editor : Border
    {
        internal string value = "";
        internal int writes;
        internal Editor()
        {
            Focusable = true;
            Width = 280;
            Height = 50;
            Child = new TextBlock { Text = "请输入", Margin = new Thickness(4), VerticalAlignment = VerticalAlignment.Center };
        }
        protected override AutomationPeer OnCreateAutomationPeer() { return new Peer(this); }
    }

    sealed class Peer : FrameworkElementAutomationPeer, IValueProvider
    {
        readonly Editor editor;
        internal Peer(Editor editor) : base(editor) { this.editor = editor; }
        protected override string GetNameCore() { return "\n"; }
        protected override string GetAutomationIdCore() { return ""; }
        protected override AutomationControlType GetAutomationControlTypeCore() { return AutomationControlType.Custom; }
        protected override string GetClassNameCore() { return "FixtureEditor"; }
        protected override List<AutomationPeer> GetChildrenCore()
        {
            return new List<AutomationPeer> { CreatePeerForElement(editor.Child) };
        }
        public override object GetPattern(PatternInterface pattern)
        {
            return pattern == PatternInterface.Value ? this : base.GetPattern(pattern);
        }
        public bool IsReadOnly { get { return false; } }
        public string Value { get { return editor.value; } }
        public void SetValue(string value)
        {
            editor.writes++;
            editor.value = value;
            ((TextBlock)editor.Child).Text = value;
            RaisePropertyChangedEvent(ValuePatternIdentifiers.ValueProperty, "", value);
        }
    }

    static void Check(bool ok, string error) { if (!ok) throw new Exception(error); }

    internal static void Run(IntPtr desktop, Func<IntPtr, bool> isolate)
    {
        Window form = null;
        var ready = new ManualResetEventSlim();
        var boxes = new Editor[2];
        Exception failure = null;
        int submitted = 0;
        var ui = new Thread(() => {
            try
            {
                Check(isolate(desktop), "Cannot isolate Custom fixture");
                var panel = new StackPanel();
                for (int i = 0; i < boxes.Length; i++)
                {
                    var row = new StackPanel { Orientation = Orientation.Horizontal };
                    boxes[i] = new Editor();
                    row.Children.Add(boxes[i]);
                    var submit = new Button { Content = "回复", Width = 65 };
                    submit.Click += (sender, args) => submitted++;
                    row.Children.Add(submit);
                    panel.Children.Add(row);
                }
                boxes[0].value = "existing";
                form = new Window { Content = panel, Left = 10, Top = 10, Width = 425, Height = 190,
                    ShowInTaskbar = false, WindowStyle = WindowStyle.None, Title = "NearDesk isolated editor" };
                form.ContentRendered += (sender, args) => ready.Set();
                form.ShowDialog();
            }
            catch (Exception e) { failure = e; ready.Set(); }
        }) { IsBackground = true };
        ui.SetApartmentState(ApartmentState.STA);
        ui.Start();
        Check(ready.Wait(6000), "Custom fixture unavailable");
        if (failure != null) throw failure;
        try
        {
            var handle = form.Dispatcher.Invoke(new Func<IntPtr>(() => new WindowInteropHelper(form).Handle));
            var root = UI.FromHandle(handle);
            var process = Process.GetCurrentProcess();
            var target = new Desktop.Target { Handle = handle, Owner = process.Id, Started = process.StartTime.ToFileTimeUtc() };
            var json = new JavaScriptSerializer();
            var query = new Request { app = process.ProcessName, window = target.Token, steps = new[] { new Step { op = "rows", text = "请输入" } } };
            Rows snapshot = null;
            var reply = json.Deserialize<Reply>(Session.Execute(query, null, ref snapshot));
            Check(reply.ok, reply.error);
            var page = json.Deserialize<RowTest.Page>(json.Serialize(reply.results[0]));
            Check(page.total == 2, "Expected two identical placeholders");
            var line = page.rows.Last();
            const string sample = "你好，Hello 9950！A+B / 3.14。";
            var step = new Step { op = "draft", name = "请输入", expect = "", text = sample,
                row = line.row, key = line.cells.Single(c => c.name == "请输入").key };
            query.steps = new[] { step };
            var live = Rows.Capture(root, process.Id, target.Token, true);
            var editor = Desktop.DraftEditor(root, process.Id, live.Resolve(step));
            Check(editor.Current.ControlType == ControlType.Custom && editor.Current.Name == "\n" &&
                editor.Current.AutomationId == "", "Failed to resolve unnamed Custom editor");
            // A non-input desktop cannot qualify as the foreground on all Windows versions.
            // Always exercise the same selector and write/readback against the isolated provider.
            var state = new Request { app = process.ProcessName, window = target.Token, steps = new[] { new Step { op = "status" } } };
            var status = json.Deserialize<Reply>(Session.Execute(state, null, ref snapshot));
            Check(status.ok, status.error);
            var front = json.Deserialize<Desktop.WindowState>(json.Serialize(status.results[0])).foreground == true;
            reply = json.Deserialize<Reply>(Session.Execute(query, null, ref snapshot));
            if (front) Check(reply.ok && json.Serialize(reply.results).Contains(sample), reply.error ?? "Unverified draft");
            else
            {
                Check(!reply.ok && boxes[1].writes == 0, "Background draft was sent");
                var pattern = (ValuePattern)editor.GetCurrentPattern(ValuePattern.Pattern);
                Desktop.FillDraft(sample, () => form.Dispatcher.Invoke(new Action(() => boxes[1].Focus())), focused => {
                    if (focused && !form.Dispatcher.Invoke(new Func<bool>(() => boxes[1].IsKeyboardFocused)))
                        throw new InvalidOperationException("Isolated editor focus lost");
                }, () => pattern.Current.Value, pattern.SetValue, () => { });
            }
            Check(boxes[1].value == sample && boxes[1].writes == 1 && boxes[0].value == "existing" &&
                boxes[0].writes == 0 && submitted == 0, "Wrong editor, repeated write or submission");
            Console.WriteLine("PASS two unnamed Custom editors, live placeholder selection, exact Unicode, no submit. Foreground={0}", front);
        }
        finally { form.Dispatcher.Invoke(new Action(form.Close)); ui.Join(3000); ready.Dispose(); }
    }
}
