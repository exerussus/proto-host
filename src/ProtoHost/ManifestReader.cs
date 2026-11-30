using System.Text.Json;
using ProtoHost.Contracts;

namespace ProtoHost;

public static class ManifestReader
{
    public static ModuleManifest Read(string dir)
    {
        string file = Path.Combine(dir, ModuleManifest.FileName);
        if (!File.Exists(file)) throw new HostException("в папке модуля нет module.json");

        ModuleManifest? m;
        try { m = JsonFile.Read<ModuleManifest>(file); }
        catch (JsonException e) { throw new HostException("module.json: " + e.Message); }

        if (m is null) throw new HostException("module.json пуст");
        if (!ModuleIds.IsValid(m.Id)) throw new HostException("module.json: " + ModuleIds.Rule);
        if (string.IsNullOrWhiteSpace(m.Cmd)) throw new HostException("module.json: не задан cmd");

        string exe = ResolveInside(dir, m.Cmd) ?? throw new HostException("module.json: cmd указывает за пределы папки модуля");
        if (!File.Exists(exe)) throw new HostException($"module.json: нет файла {m.Cmd}");
        if (m.Static is { Length: > 0 } && ResolveInside(dir, m.Static) is null)
            throw new HostException("module.json: static указывает за пределы папки модуля");
        if (m.MemoryMb < 0) throw new HostException("module.json: memoryMb не может быть отрицательным");
        return m;
    }

    /// <summary>Путь внутри папки или null, если он выходит за неё.</summary>
    public static string? ResolveInside(string dir, string relative)
    {
        string root = Path.GetFullPath(dir).TrimEnd(Path.DirectorySeparatorChar) + Path.DirectorySeparatorChar;
        string full = Path.GetFullPath(Path.Combine(root, relative));
        return full.StartsWith(root, StringComparison.Ordinal) || full + Path.DirectorySeparatorChar == root ? full : null;
    }
}
