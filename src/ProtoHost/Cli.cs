namespace ProtoHost;

/// <summary>Команды на сервере: настройка и смена админ-ключа.</summary>
public static class Cli
{
    public static void Help()
    {
        Console.WriteLine("""
            proto-host — хост модулей-бэкендов.
              ProtoHost run                              запуск (так стартует служба)
              ProtoHost init --domain <домен> [--public-port 8443] [--new-key]
              ProtoHost admin-key --new                  новый админ-ключ (старый сразу перестанет действовать)
              ProtoHost version
            Данные: PROTOHOST_ROOT (по умолчанию /var/lib/proto-host).
            """);
    }

    public static int Init(HostPaths paths, string[] args)
    {
        string? domain = Option(args, "--domain");
        if (string.IsNullOrWhiteSpace(domain))
        {
            Console.Error.WriteLine("Укажите домен: ProtoHost init --domain api.example.com");
            return 1;
        }

        paths.EnsureBase();
        HostConfig config = JsonFile.Read<HostConfig>(paths.Config) ?? new HostConfig();
        config.Domain = domain.Trim().ToLowerInvariant();
        if (Option(args, "--public-port") is { } port) config.PublicPort = int.Parse(port, System.Globalization.CultureInfo.InvariantCulture);

        string? key = null;
        if (string.IsNullOrEmpty(config.AdminKeyHash) || args.Contains("--new-key"))
        {
            key = AdminKey.Generate();
            config.AdminKeyHash = AdminKey.Hash(key);
        }
        JsonFile.Write(paths.Config, config);
        Restrict(paths.Config);

        Console.WriteLine($"Настройки: {paths.Config}");
        Console.WriteLine($"Адрес: {config.PublicUrl}");
        if (key is not null) Console.WriteLine($"ADMIN_KEY={key}");
        else Console.WriteLine("Админ-ключ не менялся (новый: ProtoHost admin-key --new).");
        return 0;
    }

    public static int AdminKeyCommand(HostPaths paths, string[] args)
    {
        if (!args.Contains("--new"))
        {
            Console.WriteLine("Ключ хранится только в виде хеша и показать его нельзя. Новый ключ: ProtoHost admin-key --new");
            return 1;
        }
        HostConfig? config = JsonFile.Read<HostConfig>(paths.Config);
        if (config is null)
        {
            Console.Error.WriteLine("Хост не настроен: ProtoHost init --domain <домен>");
            return 2;
        }
        string key = AdminKey.Generate();
        config.AdminKeyHash = AdminKey.Hash(key);
        JsonFile.Write(paths.Config, config);
        Restrict(paths.Config);
        Console.WriteLine($"ADMIN_KEY={key}");
        Console.WriteLine("Старый ключ больше не действует. На ПК: ph login " + config.PublicUrl + " <ключ>");
        return 0;
    }

    private static string? Option(string[] args, string name)
    {
        int i = Array.IndexOf(args, name);
        return i >= 0 && i + 1 < args.Length ? args[i + 1] : null;
    }

    private static void Restrict(string file)
    {
        if (!OperatingSystem.IsWindows()) File.SetUnixFileMode(file, UnixFileMode.UserRead | UnixFileMode.UserWrite);
    }
}
