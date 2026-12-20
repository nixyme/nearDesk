using System;
using System.Diagnostics;
using System.IO;
using System.Text;
using System.Text.RegularExpressions;
using System.Web.Script.Serialization;

// One unmodified Opensky CLI per interactive session, started only on first use.
// No shell, free-form prompts, model credentials, or echo of input in the reply.
internal sealed class OpenSky : IDisposable
{
    readonly string directory;
    readonly JavaScriptSerializer json = new JavaScriptSerializer();
    Process child;
    StreamWriter input;
    internal Desktop.InputObservation LastInput;

#if LOCAL_DESKTOP
    public OpenSky() { directory = @"D:\Tools\OpenSky"; }
#else
    public OpenSky(string root, string digest)
    {
        if (!Regex.IsMatch(digest, @"\A[0-9a-f]{64}\z")) throw new ArgumentException("Invalid OpenSky digest.");
        directory = Path.Combine(root, "Opensky-" + digest);
    }
#endif

    public void Prepare()
    {
        if (child != null) return;
        var node = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles), @"nodejs\node.exe");
        var start = new ProcessStartInfo(node, @"bin\opensky-cli.js --json") {
            WorkingDirectory = directory, UseShellExecute = false, CreateNoWindow = true,
            RedirectStandardInput = true, RedirectStandardOutput = true, RedirectStandardError = true,
            StandardOutputEncoding = new UTF8Encoding(false, true)
        };
        foreach (string key in new[] { "OPENROUTER_API_KEY", "AI_GATEWAY_API_KEY", "OPENSKY_CUSTOM_BASE_URL",
                                       "OPENSKY_CUSTOM_API_KEY", "NODE_OPTIONS", "NODE_PATH", "NODE_COMPILE_CACHE" })
            start.EnvironmentVariables.Remove(key);
#if !LOCAL_DESKTOP
        foreach (string key in new[] { "TMP", "TEMP", "TMPDIR" })
            start.EnvironmentVariables[key] = Path.GetDirectoryName(directory);
#endif
        child = Process.Start(start);
        child.BeginErrorReadLine();
        input = new StreamWriter(child.StandardInput.BaseStream, new UTF8Encoding(false, true)) { AutoFlush = true };
        // Wait for the native driver before checking the foreground and focus.
        Send("label NearDesk", "label");
    }

    sealed class Event
    {
        public string type { get; set; }
        public ActionStep[] steps { get; set; }
    }
    sealed class ActionStep { public string action { get; set; } }

    public void Send(string command, string action)
    {
        if (command.IndexOfAny(new[] { '\r', '\n', '\0' }) >= 0)
            throw new ArgumentException("OpenSky expects a single command.");
        input.WriteLine(command);
        bool matched = false;
        while (true)
        {
            var pending = child.StandardOutput.ReadLineAsync();
            if (!pending.Wait(6000) || pending.Result == null)
                throw new IOException("No OpenSky reply. Check the target before retrying.");
            var result = json.Deserialize<Event>(pending.Result);
            if (result.type == "action" && !matched && result.steps != null && result.steps.Length == 1 &&
                result.steps[0].action == action) matched = true;
            else if (result.type == "done" && matched) return;
            else if (result.type != "mark" || action != "label")
                throw new InvalidOperationException("OpenSky stopped. Check focus, user input and application availability.");
        }
    }

    public void Dispose()
    {
        if (child == null) return;
        using (child)
        {
            if (input != null) input.Dispose();
            if (!child.WaitForExit(1000)) child.Kill();
        }
    }
}
