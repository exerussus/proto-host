using System.Text.Json;
using ProtoHost.Contracts;

namespace Ph;

/// <summary>Куда и с каким ключом ходить. Лежит в профиле пользователя (proto-host/ph.json).</summary>
public sealed class PhConfig
{
    public string Server { get; set; } = "";
    public string Key { get; set; } = "";

    /// <summary>PH_CONFIG — другой файл настроек (например, для проверок, чтобы не трогать основной).</summary>
    public static string FilePath =>
        Environment.GetEnvironmentVariable("PH_CONFIG") is { Length: > 0 } custom
            ? custom
            : Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "proto-host", "ph.json");

    public static PhConfig Load()
    {
        if (!File.Exists(FilePath)) throw new PhException("сначала: ph login <адрес сервера> <админ-ключ>");
        return JsonSerializer.Deserialize<PhConfig>(File.ReadAllText(FilePath), JsonDefaults.Options)
               ?? throw new PhException("испорчен " + FilePath);
    }

    public void Save()
    {
        Directory.CreateDirectory(Path.GetDirectoryName(FilePath)!);
        File.WriteAllText(FilePath, JsonSerializer.Serialize(this, JsonDefaults.Options));
        if (!OperatingSystem.IsWindows()) File.SetUnixFileMode(FilePath, UnixFileMode.UserRead | UnixFileMode.UserWrite);
    }
}

public sealed class PhException(string message) : Exception(message);
