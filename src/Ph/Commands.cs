using System.IO.Compression;
using System.Net.Http.Headers;
using ProtoHost.Contracts;

namespace Ph;

public static class Commands
{
    private const string Help = """
        ph — управление proto-host.

          ph login <адрес> <ключ>        запомнить сервер, например: ph login https://api.example.com:8443 PHK-…
          ph status                      хост и все модули
          ph deploy <id> <папка|zip>     выкатить модуль (новый — сразу включается)
          ph on|off|restart <id>         включить, выключить, перезапустить
          ph rollback <id>               вернуть прошлый выпуск
          ph logs <id> [строк]           последние строки лога (по умолчанию 200)
          ph secret <id>                 имена секретов модуля
          ph secret <id> ИМЯ=значение…   задать секреты (ИМЯ= — удалить); модуль перезапустится
          ph domain <id>                 свои домены модуля
          ph domain <id> <домен>         отдать модулю свой домен: https://<домен>:<порт хоста>/ (нужна A-запись на сервер)
          ph domain <id> --remove <домен>  снять домен
          ph backup <id> [файл.zip]      скачать данные модуля
          ph remove <id>                 удалить модуль (папка уходит в корзину на сервере)
          ph self-update <папка|zip>     обновить сам хост (сборка linux-x64)
        """;

    public static async Task<int> RunAsync(string[] args)
    {
        if (args.Length == 0 || args[0] is "help" or "-h" or "--help")
        {
            Console.WriteLine(Help);
            return 0;
        }

        string command = args[0];
        if (command == "login") return await Login(args);

        PhConfig config = PhConfig.Load();
        using var api = new Api(config);

        switch (command)
        {
            case "status":
                PrintStatus(await api.Get<HostStatus>("admin/status"));
                return 0;

            case "deploy":
                Need(args, 3, "ph deploy <id> <папка|zip>");
                PrintModule(await Deploy(api, args[1], args[2]));
                return 0;

            case "on":
            case "off":
            case "restart":
            case "rollback":
                Need(args, 2, $"ph {command} <id>");
                PrintModule(await api.Post<ModuleStatus>($"admin/modules/{Id(args[1])}/{command}"));
                return 0;

            case "logs":
                Need(args, 2, "ph logs <id> [строк]");
                int lines = args.Length > 2 && int.TryParse(args[2], out int n) ? n : 200;
                Console.WriteLine(await api.GetText($"admin/modules/{Id(args[1])}/logs?lines={lines}"));
                return 0;

            case "secret":
                Need(args, 2, "ph secret <id> [ИМЯ=значение…]");
                return await Secrets(api, args);

            case "domain":
                Need(args, 2, "ph domain <id> [<домен> | --remove <домен>]");
                return await Domain(api, args);

            case "backup":
                Need(args, 2, "ph backup <id> [файл.zip]");
                string id = Id(args[1]);
                string file = args.Length > 2 ? args[2] : $"{id}-{DateTime.Now:yyyyMMdd-HHmm}.zip";
                await api.Download($"admin/modules/{id}/backup", file);
                Console.WriteLine($"сохранено: {Path.GetFullPath(file)}");
                return 0;

            case "remove":
                Need(args, 2, "ph remove <id>");
                Console.Write($"Удалить модуль {args[1]}? Данные останутся в корзине на сервере. Введите id ещё раз: ");
                if (Console.ReadLine()?.Trim() != args[1])
                {
                    Console.WriteLine("отменено");
                    return 1;
                }
                await api.Delete<Dictionary<string, object>>($"admin/modules/{Id(args[1])}");
                Console.WriteLine("удалён");
                return 0;

            case "self-update":
                Need(args, 2, "ph self-update <папка|zip>");
                await SelfUpdate(api, args[1]);
                return 0;

            default:
                Console.WriteLine(Help);
                return 1;
        }
    }

    // -- команды ---------------------------------------------------------

    private static async Task<int> Login(string[] args)
    {
        Need(args, 3, "ph login <адрес> <ключ>");
        string server = args[1].TrimEnd('/');
        if (!server.StartsWith("http", StringComparison.OrdinalIgnoreCase)) server = "https://" + server;
        var config = new PhConfig { Server = server, Key = args[2].Trim() };
        using (var api = new Api(config))
        {
            HostStatus status = await api.Get<HostStatus>("admin/status");
            Console.WriteLine($"на связи: {status.Url}, версия {status.Version}");
        }
        config.Save();
        Console.WriteLine($"запомнено в {PhConfig.FilePath}");
        return 0;
    }

    private static async Task<ModuleStatus> Deploy(Api api, string rawId, string source)
    {
        string id = Id(rawId);
        string zip = PackSource(source, requireFile: ModuleManifest.FileName, out bool temporary);
        try
        {
            Console.WriteLine($"выкатываю {id}: {new FileInfo(zip).Length / 1024 / 1024.0:0.0} МБ…");
            await using FileStream stream = File.OpenRead(zip);
            var content = new StreamContent(stream);
            content.Headers.ContentType = new MediaTypeHeaderValue("application/zip");
            return await api.Post<ModuleStatus>($"admin/modules/{id}/deploy", content);
        }
        finally
        {
            if (temporary) File.Delete(zip);
        }
    }

    private static async Task SelfUpdate(Api api, string source)
    {
        string zip = PackSource(source, requireFile: "ProtoHost", out bool temporary);
        try
        {
            Console.WriteLine($"отправляю сборку хоста: {new FileInfo(zip).Length / 1024 / 1024.0:0.0} МБ…");
            await using FileStream stream = File.OpenRead(zip);
            var content = new StreamContent(stream);
            content.Headers.ContentType = new MediaTypeHeaderValue("application/zip");
            var result = await api.Post<Dictionary<string, object>>("admin/self-update", content);
            Console.WriteLine($"принято ({result.GetValueOrDefault("release")}), хост перезапускается. Проверка через пару секунд: ph status");
        }
        finally
        {
            if (temporary) File.Delete(zip);
        }
    }

    private static async Task<int> Secrets(Api api, string[] args)
    {
        string id = Id(args[1]);
        if (args.Length == 2)
        {
            string[] names = await api.Get<string[]>($"admin/modules/{id}/secrets");
            Console.WriteLine(names.Length == 0 ? "секретов нет" : string.Join('\n', names));
            return 0;
        }

        var changes = new Dictionary<string, string>();
        foreach (string pair in args[2..])
        {
            int eq = pair.IndexOf('=');
            if (eq <= 0) throw new PhException($"«{pair}»: нужно ИМЯ=значение");
            changes[pair[..eq]] = pair[(eq + 1)..];
        }
        string[] result = await api.Put<string[]>($"admin/modules/{id}/secrets", changes);
        Console.WriteLine("секреты: " + (result.Length == 0 ? "нет" : string.Join(", ", result)));
        return 0;
    }

    private static async Task<int> Domain(Api api, string[] args)
    {
        string id = Id(args[1]);
        HostStatus status = await api.Get<HostStatus>("admin/status");
        ModuleStatus module = status.Modules.FirstOrDefault(m => m.Id == id) ?? throw new PhException($"модуля {id} нет");
        if (args.Length == 2)
        {
            Console.WriteLine(module.Domains.Length == 0 ? "своих доменов нет" : string.Join('\n', module.DomainUrls));
            return 0;
        }

        bool remove = args[2] == "--remove";
        Need(args, remove ? 4 : 3, "ph domain <id> [<домен> | --remove <домен>]");
        string domain = ModuleDomains.Normalize(remove ? args[3] : args[2]) ?? throw new PhException(ModuleDomains.Rule);
        var domains = module.Domains.ToList();
        if (remove)
        {
            if (!domains.Remove(domain)) throw new PhException($"у модуля {id} нет домена {domain}");
        }
        else if (!domains.Contains(domain)) domains.Add(domain);

        ModuleStatus result = await api.Put<ModuleStatus>($"admin/modules/{id}/domains", domains);
        PrintModule(result);
        if (!remove) Console.WriteLine("сертификат выпускается при первом заходе на домен (несколько секунд); A-запись домена должна указывать на сервер");
        return 0;
    }

    // -- вывод -----------------------------------------------------------

    private static void PrintStatus(HostStatus s)
    {
        Console.WriteLine($"{s.Url} · версия {s.Version} · работает {Uptime(s.UptimeSeconds)} · свободно {s.DiskFreeMb / 1024.0:0.0} ГБ");
        if (s.Modules.Count == 0)
        {
            Console.WriteLine("модулей нет — ph deploy <id> <папка>");
            return;
        }
        foreach (ModuleStatus m in s.Modules) PrintModule(m);
    }

    private static void PrintModule(ModuleStatus m)
    {
        string memory = m.MemoryLimitMb > 0 ? $"{m.MemoryMb}/{m.MemoryLimitMb} МБ" : $"{m.MemoryMb} МБ";
        string line = $"{m.Id,-16} {(m.Enabled ? "вкл " : "выкл")}  {StateName(m.State),-14} выпуск {m.Release,-3} {memory,-12} перезапусков {m.Restarts}";
        Console.WriteLine(line);
        Console.WriteLine($"{"",-16} {m.Url}");
        foreach (string url in m.DomainUrls) Console.WriteLine($"{"",-16} {url}");
        if (!string.IsNullOrEmpty(m.LastError) && m.State != ModuleStates.Running) Console.WriteLine($"{"",-16} последняя ошибка: {m.LastError}");
    }

    private static string StateName(string state) => state switch
    {
        ModuleStates.Running => "работает",
        ModuleStates.Starting => "запускается",
        ModuleStates.Restarting => "перезапуск",
        ModuleStates.Crashed => "упал",
        ModuleStates.NoRelease => "не выкачен",
        _ => "остановлен",
    };

    private static string Uptime(long seconds)
    {
        var t = TimeSpan.FromSeconds(seconds);
        if (t.TotalDays >= 1) return $"{(int)t.TotalDays} д {t.Hours} ч";
        if (t.TotalHours >= 1) return $"{(int)t.TotalHours} ч {t.Minutes} мин";
        return $"{t.Minutes} мин";
    }

    // -- помощники -------------------------------------------------------

    /// <summary>Папка → временный zip (содержимое папки в корне архива); zip — как есть.</summary>
    private static string PackSource(string source, string requireFile, out bool temporary)
    {
        if (File.Exists(source) && source.EndsWith(".zip", StringComparison.OrdinalIgnoreCase))
        {
            temporary = false;
            return source;
        }
        if (!Directory.Exists(source)) throw new PhException($"нет папки или zip-файла «{source}»");
        if (!File.Exists(Path.Combine(source, requireFile))) throw new PhException($"в папке «{source}» нет {requireFile}");

        string zip = Path.Combine(Path.GetTempPath(), $"ph-{Guid.NewGuid():N}.zip");
        ZipFile.CreateFromDirectory(source, zip, CompressionLevel.Fastest, includeBaseDirectory: false);
        temporary = true;
        return zip;
    }

    private static string Id(string id)
    {
        if (!ModuleIds.IsValid(id)) throw new PhException(ModuleIds.Rule);
        return id;
    }

    private static void Need(string[] args, int count, string usage)
    {
        if (args.Length < count) throw new PhException("использование: " + usage);
    }
}
