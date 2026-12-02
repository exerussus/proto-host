using System.IO.Compression;
using ProtoHost.Contracts;

namespace ProtoHost;

/// <summary>
/// Все модули хоста: загрузка при старте, выкатка, вкл/выкл, откат, удаление, секреты, бэкапы, маршруты.
/// Операции над набором модулей идут по очереди (_gate); процессы ведёт <see cref="ModuleRunner"/>.
/// </summary>
public sealed class Supervisor(HostPaths paths, HostConfig config, ProxyRoutes routes, ILogger<Supervisor> log) : IHostedService
{
    private readonly SemaphoreSlim _gate = new(1, 1);
    private readonly Dictionary<string, ModuleRunner> _modules = new(StringComparer.Ordinal);
    private Timer? _memoryTimer;

    public DateTimeOffset StartedAt { get; } = DateTimeOffset.Now;

    // -- жизненный цикл хоста --------------------------------------------

    public async Task StartAsync(CancellationToken cancellationToken)
    {
        paths.EnsureBase();
        foreach (string dir in Directory.GetDirectories(paths.Modules))
        {
            string id = Path.GetFileName(dir);
            if (!ModuleIds.IsValid(id)) continue;
            lock (_modules) _modules[id] = new ModuleRunner(id, paths, config);
        }

        foreach (ModuleRunner m in Snapshot())
            if (m.State.Enabled) await m.StartAsync();

        UpdateRoutes();
        _memoryTimer = new Timer(_ => { foreach (ModuleRunner m in Snapshot()) m.CheckMemory(); }, null, TimeSpan.FromSeconds(5), TimeSpan.FromSeconds(5));
        log.LogInformation("proto-host: модулей {Count}, адрес {Url}", Snapshot().Count, config.PublicUrl);
    }

    public async Task StopAsync(CancellationToken cancellationToken)
    {
        _memoryTimer?.Dispose();
        await Task.WhenAll(Snapshot().Select(m => m.StopAsync()));
    }

    // -- запросы ---------------------------------------------------------

    public List<ModuleRunner> Snapshot()
    {
        lock (_modules) return _modules.Values.OrderBy(m => m.Id, StringComparer.Ordinal).ToList();
    }

    public ModuleRunner Get(string id)
    {
        if (!ModuleIds.IsValid(id)) throw new HostException(ModuleIds.Rule);
        lock (_modules)
            return _modules.TryGetValue(id, out ModuleRunner? m) ? m : throw new HostException($"модуля {id} нет", 404);
    }

    public bool TryGetStaticRoot(string id, out string root)
    {
        root = "";
        ModuleRunner? m;
        lock (_modules) _modules.TryGetValue(id, out m);
        if (m is null || !m.State.Enabled || m.StaticRoot is not { } dir) return false;
        root = dir;
        return true;
    }

    public HostStatus Status()
    {
        long free = 0;
        try { free = new DriveInfo(paths.Root).AvailableFreeSpace / (1024 * 1024); }
        catch (Exception) { }
        return new HostStatus
        {
            Version = typeof(Supervisor).Assembly.GetName().Version?.ToString(3) ?? "?",
            Url = config.PublicUrl,
            UptimeSeconds = (long)(DateTimeOffset.Now - StartedAt).TotalSeconds,
            DiskFreeMb = free,
            Modules = Snapshot().Select(m => m.Status()).ToList(),
        };
    }

    // -- выкатка ---------------------------------------------------------

    /// <summary>Принять zip модуля: новый выпуск, переключиться на него, перезапустить. Новый модуль включается.</summary>
    public async Task<ModuleStatus> DeployAsync(string id, Stream zip, CancellationToken token)
    {
        if (!ModuleIds.IsValid(id)) throw new HostException(ModuleIds.Rule);

        string upload = Path.Combine(paths.Incoming, Guid.NewGuid().ToString("N"));
        string archive = upload + ".zip";
        try
        {
            await using (FileStream file = File.Create(archive)) await zip.CopyToAsync(file, token);

            try { ZipFile.ExtractToDirectory(archive, upload); }
            catch (InvalidDataException) { throw new HostException("это не zip-архив"); }
            catch (IOException e) { throw new HostException("архив не распаковался: " + e.Message); }

            ManifestReader.Read(upload, id);

            await _gate.WaitAsync(token);
            try
            {
                ModuleRunner module;
                bool isNew;
                lock (_modules) isNew = !_modules.ContainsKey(id);
                if (isNew)
                {
                    Directory.CreateDirectory(paths.Releases(id));
                    module = new ModuleRunner(id, paths, config);
                    module.State.Enabled = true;
                    module.State.Port = FreePort();
                    lock (_modules) _modules[id] = module;
                }
                else module = Get(id);

                int release = module.State.Releases.Count == 0 ? 1 : module.State.Releases.Max() + 1;
                Directory.CreateDirectory(paths.Releases(id));
                Directory.Move(upload, paths.Release(id, release));
                module.State.Releases.Add(release);
                module.State.Current = release;
                TrimReleases(module);
                module.SaveState();
                module.Log.Write("host", $"выкачен выпуск {release}");

                if (module.State.Enabled) await module.RestartAsync();
                UpdateRoutes();
                return module.Status();
            }
            finally { _gate.Release(); }
        }
        finally
        {
            TryDelete(archive);
            TryDeleteDir(upload);
        }
    }

    public async Task<ModuleStatus> SetEnabledAsync(string id, bool enabled)
    {
        await _gate.WaitAsync();
        try
        {
            ModuleRunner m = Get(id);
            m.State.Enabled = enabled;
            m.SaveState();
            if (enabled) await m.RestartAsync();
            else await m.StopAsync();
            UpdateRoutes();
            return m.Status();
        }
        finally { _gate.Release(); }
    }

    public async Task<ModuleStatus> RestartAsync(string id)
    {
        await _gate.WaitAsync();
        try
        {
            ModuleRunner m = Get(id);
            if (!m.State.Enabled) throw new HostException($"модуль {id} выключен — ph on {id}");
            await m.RestartAsync();
            return m.Status();
        }
        finally { _gate.Release(); }
    }

    public async Task<ModuleStatus> RollbackAsync(string id)
    {
        await _gate.WaitAsync();
        try
        {
            ModuleRunner m = Get(id);
            int previous = m.State.Releases.Where(r => r < m.State.Current).DefaultIfEmpty(0).Max();
            if (previous == 0) throw new HostException("откатываться некуда: старших выпусков нет");
            m.State.Current = previous;
            m.SaveState();
            m.Log.Write("host", $"откат на выпуск {previous}");
            if (m.State.Enabled) await m.RestartAsync();
            UpdateRoutes();
            return m.Status();
        }
        finally { _gate.Release(); }
    }

    /// <summary>Удалить модуль: процесс останавливается, папка уходит в trash (данные не стираются).</summary>
    public async Task RemoveAsync(string id)
    {
        await _gate.WaitAsync();
        try
        {
            ModuleRunner m = Get(id);
            await m.StopAsync();
            lock (_modules) _modules.Remove(id);
            UpdateRoutes();
            string target = Path.Combine(paths.Trash, $"{id}-{DateTime.Now:yyyyMMdd-HHmmss}");
            Directory.Move(paths.Module(id), target);
        }
        finally { _gate.Release(); }
    }

    // -- свои домены -----------------------------------------------------

    /// <summary>Заменить список доменов модуля. Домен — только у одного модуля и не адрес самого хоста.</summary>
    public async Task<ModuleStatus> SetDomainsAsync(string id, string[] domains)
    {
        await _gate.WaitAsync();
        try
        {
            ModuleRunner m = Get(id);
            var list = new List<string>();
            foreach (string raw in domains ?? [])
            {
                string d = ModuleDomains.Normalize(raw) ?? throw new HostException($"«{raw}»: {ModuleDomains.Rule}");
                if (d == config.Domain) throw new HostException($"{d} — адрес самого хоста");
                ModuleRunner? owner = Snapshot().FirstOrDefault(o => o.Id != id && o.State.Domains.Contains(d));
                if (owner is not null) throw new HostException($"{d} уже у модуля {owner.Id}");
                if (!list.Contains(d)) list.Add(d);
            }
            list.Sort(StringComparer.Ordinal);
            m.State.Domains = list;
            m.SaveState();
            m.Log.Write("host", list.Count == 0 ? "свои домены сняты" : "свои домены: " + string.Join(", ", list));
            UpdateRoutes();
            return m.Status();
        }
        finally { _gate.Release(); }
    }

    /// <summary>Домен принадлежит хосту или одному из модулей — для выпуска сертификата по запросу (Caddy on_demand).</summary>
    public bool IsKnownDomain(string? host)
    {
        string? d = ModuleDomains.Normalize(host);
        if (d is null) return false;
        return d == config.Domain || Snapshot().Any(m => m.State.Domains.Contains(d));
    }

    /// <summary>Запрос пришёл на свой домен модуля (не на адрес хоста).</summary>
    public bool IsModuleDomain(string? host)
    {
        string? d = ModuleDomains.Normalize(host);
        return d is not null && d != config.Domain && Snapshot().Any(m => m.State.Domains.Contains(d));
    }

    // -- секреты ---------------------------------------------------------

    public string[] SecretNames(string id)
    {
        Get(id);
        var secrets = JsonFile.Read<Dictionary<string, string>>(paths.Secrets(id)) ?? new Dictionary<string, string>();
        return secrets.Keys.OrderBy(k => k, StringComparer.Ordinal).ToArray();
    }

    /// <summary>Пустое значение удаляет секрет. Включённый модуль перезапускается.</summary>
    public async Task<string[]> SetSecretsAsync(string id, Dictionary<string, string> changes)
    {
        await _gate.WaitAsync();
        try
        {
            ModuleRunner m = Get(id);
            var secrets = JsonFile.Read<Dictionary<string, string>>(paths.Secrets(id)) ?? new Dictionary<string, string>();
            foreach (var kv in changes)
            {
                if (!IsSecretName(kv.Key)) throw new HostException($"имя секрета «{kv.Key}»: латиница, цифры и _, начинается с буквы");
                if (string.IsNullOrEmpty(kv.Value)) secrets.Remove(kv.Key);
                else secrets[kv.Key] = kv.Value;
            }
            JsonFile.Write(paths.Secrets(id), secrets);
            if (!OperatingSystem.IsWindows()) File.SetUnixFileMode(paths.Secrets(id), UnixFileMode.UserRead | UnixFileMode.UserWrite);
            if (m.State.Enabled) await m.RestartAsync();
            return secrets.Keys.OrderBy(k => k, StringComparer.Ordinal).ToArray();
        }
        finally { _gate.Release(); }
    }

    private static bool IsSecretName(string name)
        => name.Length is > 0 and <= 64 && char.IsAsciiLetter(name[0]) && name.All(c => char.IsAsciiLetterOrDigit(c) || c == '_')
           && !name.StartsWith("PROTO_", StringComparison.Ordinal);

    // -- бэкапы ----------------------------------------------------------

    /// <summary>Архив папки данных модуля во временный файл (вызывающий удаляет).</summary>
    public string CreateBackupFile(string id)
    {
        Get(id);
        string data = paths.Data(id);
        Directory.CreateDirectory(data);
        string file = Path.Combine(paths.Incoming, $"backup-{id}-{Guid.NewGuid():N}.zip");
        ZipFile.CreateFromDirectory(data, file, CompressionLevel.Optimal, includeBaseDirectory: false);
        return file;
    }

    /// <summary>Ночной бэкап всех модулей: backups/&lt;id&gt;/&lt;дата&gt;.zip, старые сверх BackupKeep удаляются.</summary>
    public void NightlyBackup()
    {
        foreach (ModuleRunner m in Snapshot())
        {
            try
            {
                string dir = paths.Backups(m.Id);
                Directory.CreateDirectory(dir);
                string target = Path.Combine(dir, $"{DateTime.Now:yyyyMMdd}.zip");
                string temp = CreateBackupFile(m.Id);
                File.Move(temp, target, overwrite: true);
                foreach (string old in Directory.GetFiles(dir, "*.zip").OrderDescending(StringComparer.Ordinal).Skip(Math.Max(1, config.BackupKeep)))
                    File.Delete(old);
            }
            catch (Exception e)
            {
                log.LogWarning("бэкап {Id}: {Error}", m.Id, e.Message);
            }
        }
    }

    // -- внутреннее ------------------------------------------------------

    private void UpdateRoutes() => routes.Update(Snapshot());

    private int FreePort()
    {
        var used = new HashSet<int>(Snapshot().Select(m => m.State.Port));
        int port = config.PortRangeStart;
        while (used.Contains(port)) port++;
        return port;
    }

    private void TrimReleases(ModuleRunner m)
    {
        int keep = Math.Max(1, config.KeepReleases);
        foreach (int old in m.State.Releases.Where(r => r != m.State.Current).OrderDescending().Skip(keep - 1).ToList())
        {
            TryDeleteDir(paths.Release(m.Id, old));
            m.State.Releases.Remove(old);
        }
    }

    private static void TryDelete(string file)
    {
        try { if (File.Exists(file)) File.Delete(file); }
        catch (IOException) { }
    }

    private static void TryDeleteDir(string dir)
    {
        try { if (Directory.Exists(dir)) Directory.Delete(dir, recursive: true); }
        catch (IOException) { }
    }
}
