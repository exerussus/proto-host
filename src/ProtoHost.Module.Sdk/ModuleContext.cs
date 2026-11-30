using System.Globalization;

namespace ProtoHost.Module;

/// <summary>
/// Что хост сообщает модулю через окружение: PROTO_MODULE, PROTO_PORT, PROTO_DATA, PROTO_URL, плюс секреты
/// (ph secret). Без хоста (dotnet run на ПК) — локальные значения: порт 5100, папка ./data.
/// </summary>
public sealed class ModuleContext
{
    public const int LocalPort = 5100;

    private ModuleContext(string id, int port, string dataDir, string publicUrl, bool hosted)
    {
        Id = id;
        Port = port;
        DataDir = dataDir;
        PublicUrl = publicUrl;
        IsHosted = hosted;
    }

    public string Id { get; }
    public int Port { get; }

    /// <summary>Папка данных модуля: переживает выкатки, попадает в бэкапы.</summary>
    public string DataDir { get; }

    /// <summary>Публичный адрес модуля, например https://api.example.com:8443/m/echo.</summary>
    public string PublicUrl { get; }

    /// <summary>true — запущен хостом на сервере.</summary>
    public bool IsHosted { get; }

    /// <summary>Секрет, заданный через ph secret (или переменная окружения при локальном запуске).</summary>
    public string? Secret(string name) => Environment.GetEnvironmentVariable(name);

    public static ModuleContext FromEnvironment()
    {
        string? id = Environment.GetEnvironmentVariable("PROTO_MODULE");
        bool hosted = !string.IsNullOrEmpty(id);
        int port = int.TryParse(Environment.GetEnvironmentVariable("PROTO_PORT"), NumberStyles.Integer, CultureInfo.InvariantCulture, out int p) ? p : LocalPort;
        string data = Environment.GetEnvironmentVariable("PROTO_DATA") is { Length: > 0 } d ? d : Path.Combine(Directory.GetCurrentDirectory(), "data");
        string url = Environment.GetEnvironmentVariable("PROTO_URL") is { Length: > 0 } u ? u : $"http://localhost:{port}";
        return new ModuleContext(hosted ? id! : "local", port, Path.GetFullPath(data), url, hosted);
    }
}
