using System.Text;

namespace ProtoHost;

/// <summary>Лог модуля: строки stdout/stderr с временем, файл по кругу (2 МБ, одна старая копия).</summary>
public sealed class ModuleLog
{
    private const long MaxBytes = 2 * 1024 * 1024;
    private readonly object _sync = new();
    private readonly string _file;
    private readonly string _old;

    public ModuleLog(string dir)
    {
        Directory.CreateDirectory(dir);
        _file = Path.Combine(dir, "module.log");
        _old = Path.Combine(dir, "module.1.log");
    }

    public void Write(string source, string line)
    {
        string text = $"{DateTime.Now:yyyy-MM-dd HH:mm:ss} {source} {line}\n";
        lock (_sync)
        {
            try
            {
                if (File.Exists(_file) && new FileInfo(_file).Length > MaxBytes) File.Move(_file, _old, overwrite: true);
                File.AppendAllText(_file, text, Encoding.UTF8);
            }
            catch (IOException)
            {
                // лог не должен ронять модуль
            }
        }
    }

    public string Tail(int lines)
    {
        lines = Math.Clamp(lines, 1, 5000);
        lock (_sync)
        {
            var result = new List<string>();
            foreach (string file in new[] { _file, _old })
            {
                if (result.Count >= lines || !File.Exists(file)) continue;
                string[] all = File.ReadAllLines(file, Encoding.UTF8);
                int take = Math.Min(lines - result.Count, all.Length);
                result.InsertRange(0, all[^take..]);
            }
            return string.Join('\n', result);
        }
    }
}
