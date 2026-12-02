using System.Diagnostics;
using ProtoHost.Contracts;

namespace ProtoHost;

/// <summary>
/// Один модуль: процесс, его лог, перезапуск при падении (1, 2, 5, 10, 30 с), остановка после 10 падений
/// за 10 минут, контроль памяти. Операции запуска и остановки идут по очереди через _gate.
/// </summary>
public sealed class ModuleRunner
{
    private static readonly int[] BackoffSeconds = [1, 2, 5, 10, 30];
    private const int CrashLimit = 10;
    private static readonly TimeSpan CrashWindow = TimeSpan.FromMinutes(10);
    private static readonly TimeSpan StopTimeout = TimeSpan.FromSeconds(8);

    private readonly HostPaths _paths;
    private readonly HostConfig _config;
    private readonly SemaphoreSlim _gate = new(1, 1);
    private readonly object _sync = new();
    private readonly Queue<DateTime> _crashes = new();

    private Process? _process;
    private bool _stopping;
    private CancellationTokenSource? _pendingRestart;
    private string _status;
    private string? _lastError;
    private int _restarts;
    private DateTimeOffset? _startedAt;
    private long _memoryBytes;

    public ModuleRunner(string id, HostPaths paths, HostConfig config)
    {
        Id = id;
        _paths = paths;
        _config = config;
        Log = new ModuleLog(paths.Logs(id));
        State = JsonFile.Read<ModuleState>(paths.State(id)) ?? new ModuleState();
        _status = State.Current == 0 ? ModuleStates.NoRelease : ModuleStates.Off;
        if (State.Current > 0)
        {
            try { Manifest = ManifestReader.Read(paths.Release(id, State.Current), id); }
            catch (HostException e) { _lastError = e.Message; }
        }
    }

    public string Id { get; }
    public ModuleState State { get; }
    public ModuleManifest? Manifest { get; private set; }
    public ModuleLog Log { get; }

    public void SaveState() => JsonFile.Write(_paths.State(Id), State);

    /// <summary>Папка статики текущего выпуска или null.</summary>
    public string? StaticRoot
    {
        get
        {
            ModuleManifest? m = Manifest;
            if (m?.Static is not { Length: > 0 } dir || State.Current == 0) return null;
            return ManifestReader.ResolveInside(_paths.Release(Id, State.Current), dir);
        }
    }

    public ModuleStatus Status()
    {
        lock (_sync)
        {
            return new ModuleStatus
            {
                Id = Id,
                Name = Manifest?.Name ?? "",
                Enabled = State.Enabled,
                State = _status,
                Release = State.Current,
                Releases = State.Releases.ToArray(),
                Pid = _process is { } p && !SafeHasExited(p) ? p.Id : null,
                MemoryMb = (int)(_memoryBytes / (1024 * 1024)),
                MemoryLimitMb = Manifest?.MemoryMb ?? 0,
                Restarts = _restarts,
                LastError = _lastError,
                StartedAt = _startedAt,
                Url = _config.ModuleUrl(Id) + "/",
                Domains = State.Domains.ToArray(),
                DomainUrls = State.Domains.Select(_config.DomainUrl).ToArray(),
            };
        }
    }

    public async Task StartAsync()
    {
        await _gate.WaitAsync();
        try { StartLocked(); }
        finally { _gate.Release(); }
    }

    public async Task StopAsync()
    {
        await _gate.WaitAsync();
        try { await StopLocked(); }
        finally { _gate.Release(); }
    }

    public async Task RestartAsync()
    {
        await _gate.WaitAsync();
        try
        {
            await StopLocked();
            lock (_sync) _crashes.Clear();
            StartLocked();
        }
        finally { _gate.Release(); }
    }

    /// <summary>Раз в несколько секунд: обновить память, при превышении лимита — убить (дальше сработает перезапуск).</summary>
    public void CheckMemory()
    {
        Process? p;
        lock (_sync) p = _process;
        if (p is null) return;
        try
        {
            p.Refresh();
            if (p.HasExited) return;
            long bytes = p.WorkingSet64;
            int limit = Manifest?.MemoryMb ?? 0;
            lock (_sync) _memoryBytes = bytes;
            if (limit > 0 && bytes > (long)limit * 1024 * 1024)
            {
                Log.Write("host", $"память {bytes / (1024 * 1024)} МБ больше лимита {limit} МБ — перезапуск");
                lock (_sync) _lastError = "превышен лимит памяти";
                p.Kill(entireProcessTree: true);
            }
        }
        catch (InvalidOperationException) { }
        catch (System.ComponentModel.Win32Exception) { }
    }

    // -- внутреннее ------------------------------------------------------

    private void StartLocked()
    {
        CancelPendingRestart();
        if (State.Current == 0)
        {
            lock (_sync) _status = ModuleStates.NoRelease;
            return;
        }

        string dir = _paths.Release(Id, State.Current);
        ModuleManifest manifest;
        try { manifest = ManifestReader.Read(dir, Id); }
        catch (HostException e)
        {
            lock (_sync) { _status = ModuleStates.Crashed; _lastError = e.Message; }
            Log.Write("host", e.Message);
            return;
        }
        Manifest = manifest;

        string exe = ManifestReader.ResolveInside(dir, manifest.Cmd)!;
        MakeExecutable(exe);
        Directory.CreateDirectory(_paths.Data(Id));

        var psi = new ProcessStartInfo(exe)
        {
            WorkingDirectory = dir,
            UseShellExecute = false,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
        };
        foreach (string arg in manifest.Args) psi.ArgumentList.Add(arg);
        psi.Environment.Remove("PROTOHOST_ROOT");
        foreach (var secret in ReadSecrets()) psi.Environment[secret.Key] = secret.Value;
        psi.Environment["PROTO_MODULE"] = Id;
        psi.Environment["PROTO_PORT"] = State.Port.ToString(System.Globalization.CultureInfo.InvariantCulture);
        psi.Environment["PROTO_DATA"] = _paths.Data(Id);
        psi.Environment["PROTO_URL"] = _config.ModuleUrl(Id);
        psi.Environment["DOTNET_CLI_TELEMETRY_OPTOUT"] = "1";

        var process = new Process { StartInfo = psi, EnableRaisingEvents = true };
        process.OutputDataReceived += (_, e) => { if (e.Data is not null) Log.Write("out", e.Data); };
        process.ErrorDataReceived += (_, e) => { if (e.Data is not null) Log.Write("err", e.Data); };
        process.Exited += (_, _) => OnExited(process);

        lock (_sync)
        {
            _stopping = false;
            _status = ModuleStates.Starting;
        }

        try
        {
            process.Start();
            process.BeginOutputReadLine();
            process.BeginErrorReadLine();
        }
        catch (Exception e)
        {
            Log.Write("host", "не запустился: " + e.Message);
            lock (_sync)
            {
                _lastError = "не запустился: " + e.Message;
                RecordCrashAndScheduleLocked();
            }
            return;
        }

        lock (_sync)
        {
            _process = process;
            _status = ModuleStates.Running;
            _startedAt = DateTimeOffset.Now;
            _memoryBytes = 0;
        }
        Log.Write("host", $"запущен выпуск {State.Current}, порт {State.Port}, pid {process.Id}");
    }

    private async Task StopLocked()
    {
        CancelPendingRestart();
        Process? p;
        lock (_sync)
        {
            p = _process;
            _stopping = true;
        }

        if (p is not null)
        {
            try
            {
                if (!p.HasExited)
                {
                    Signals.Terminate(p.Id);
                    using var timeout = new CancellationTokenSource(StopTimeout);
                    try { await p.WaitForExitAsync(timeout.Token); }
                    catch (OperationCanceledException)
                    {
                        p.Kill(entireProcessTree: true);
                        await p.WaitForExitAsync();
                    }
                }
            }
            catch (InvalidOperationException) { }
            Log.Write("host", "остановлен");
        }

        lock (_sync)
        {
            _process = null;
            _status = State.Current == 0 ? ModuleStates.NoRelease : ModuleStates.Off;
            _startedAt = null;
            _memoryBytes = 0;
            _stopping = false;
        }
        p?.Dispose();
    }

    private void OnExited(Process p)
    {
        lock (_sync)
        {
            if (!ReferenceEquals(p, _process) || _stopping) return;
            int code = SafeExitCode(p);
            _process = null;
            _startedAt = null;
            _memoryBytes = 0;
            if (_lastError != "превышен лимит памяти") _lastError = $"процесс завершился с кодом {code}";
            Log.Write("host", $"процесс завершился, код {code}");
            RecordCrashAndScheduleLocked();
        }
    }

    /// <summary>Вызывается под _sync.</summary>
    private void RecordCrashAndScheduleLocked()
    {
        DateTime now = DateTime.UtcNow;
        _crashes.Enqueue(now);
        while (_crashes.Count > 0 && now - _crashes.Peek() > CrashWindow) _crashes.Dequeue();

        if (_crashes.Count >= CrashLimit)
        {
            _status = ModuleStates.Crashed;
            Log.Write("host", $"{CrashLimit} падений за {CrashWindow.TotalMinutes:0} минут — модуль остановлен до ph restart {Id}");
            return;
        }

        int delay = BackoffSeconds[Math.Min(_crashes.Count - 1, BackoffSeconds.Length - 1)];
        _status = ModuleStates.Restarting;
        _restarts++;

        var cts = new CancellationTokenSource();
        _pendingRestart = cts;
        _ = Task.Run(async () =>
        {
            try { await Task.Delay(TimeSpan.FromSeconds(delay), cts.Token); }
            catch (OperationCanceledException) { return; }

            await _gate.WaitAsync();
            try
            {
                if (!cts.IsCancellationRequested && State.Enabled) StartLocked();
            }
            finally { _gate.Release(); }
        });
    }

    private void CancelPendingRestart()
    {
        CancellationTokenSource? cts;
        lock (_sync)
        {
            cts = _pendingRestart;
            _pendingRestart = null;
        }
        cts?.Cancel();
    }

    private Dictionary<string, string> ReadSecrets()
        => JsonFile.Read<Dictionary<string, string>>(_paths.Secrets(Id)) ?? new Dictionary<string, string>();

    private static void MakeExecutable(string file)
    {
        if (OperatingSystem.IsWindows()) return;
        try
        {
            File.SetUnixFileMode(file, File.GetUnixFileMode(file) | UnixFileMode.UserExecute | UnixFileMode.GroupExecute);
        }
        catch (IOException) { }
        catch (UnauthorizedAccessException) { }
    }

    private static bool SafeHasExited(Process p)
    {
        try { return p.HasExited; }
        catch (InvalidOperationException) { return true; }
    }

    private static int SafeExitCode(Process p)
    {
        try { return p.ExitCode; }
        catch (InvalidOperationException) { return -1; }
    }
}
