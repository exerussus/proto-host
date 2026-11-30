using System.Globalization;

namespace ProtoHost;

/// <summary>Раскладка данных хоста. Корень — PROTOHOST_ROOT (по умолчанию /var/lib/proto-host).</summary>
public sealed class HostPaths
{
    public HostPaths(string root) => Root = Path.GetFullPath(root);

    public string Root { get; }
    public string Config => Path.Combine(Root, "host.json");
    public string Modules => Path.Combine(Root, "modules");
    public string Incoming => Path.Combine(Root, "incoming");
    public string Trash => Path.Combine(Root, "trash");

    public string Module(string id) => Path.Combine(Modules, id);
    public string Releases(string id) => Path.Combine(Module(id), "releases");
    public string Release(string id, int n) => Path.Combine(Releases(id), n.ToString(CultureInfo.InvariantCulture));
    public string Data(string id) => Path.Combine(Module(id), "data");
    public string Logs(string id) => Path.Combine(Module(id), "logs");
    public string State(string id) => Path.Combine(Module(id), "state.json");
    public string Secrets(string id) => Path.Combine(Module(id), "secrets.json");
    public string Backups(string id) => Path.Combine(Root, "backups", id);

    /// <summary>Папка, из которой запущен хост (/opt/proto-host/releases/&lt;версия&gt;).</summary>
    public static string AppDir => AppContext.BaseDirectory;

    public static string FromEnvironment()
        => Environment.GetEnvironmentVariable("PROTOHOST_ROOT") is { Length: > 0 } root ? root : "/var/lib/proto-host";

    public void EnsureBase()
    {
        Directory.CreateDirectory(Root);
        Directory.CreateDirectory(Modules);
        Directory.CreateDirectory(Incoming);
        Directory.CreateDirectory(Trash);
    }
}
