using System.Text.Json;
using ProtoHost.Contracts;

namespace ProtoHost;

/// <summary>Чтение и атомарная запись JSON (через временный файл).</summary>
public static class JsonFile
{
    public static T? Read<T>(string path) where T : class
    {
        if (!File.Exists(path)) return null;
        return JsonSerializer.Deserialize<T>(File.ReadAllText(path), JsonDefaults.Options);
    }

    public static void Write<T>(string path, T value)
    {
        Directory.CreateDirectory(Path.GetDirectoryName(path)!);
        string tmp = path + ".tmp";
        File.WriteAllText(tmp, JsonSerializer.Serialize(value, JsonDefaults.Options));
        File.Move(tmp, path, overwrite: true);
    }
}
