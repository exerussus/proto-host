using System.Collections.Concurrent;
using System.Text;
using System.Text.Encodings.Web;
using System.Text.Json;
using System.Text.RegularExpressions;
using Microsoft.Data.Sqlite;

namespace ProtoHost.Module;

/// <summary>
/// Именованные таблицы: сетка строк, первая строка — заголовки, первая колонка — ID строки.
/// Каждая таблица хранится в SQLite модуля целиком (JSON) — рассчитано на конфиги и контент, а не на миллионы строк.
/// Изменения идут по очереди (один замок на модуль).
/// </summary>
public sealed partial class TableStore
{
    public const int MaxTableChars = 8 * 1024 * 1024;

    public const string TooBig = "таблица больше 8 МБ";

    // кириллица как есть, а не \uXXXX: иначе предел таблицы для русского текста был бы вшестеро меньше
    private static readonly JsonSerializerOptions GridJson = new() { Encoder = JavaScriptEncoder.UnsafeRelaxedJsonEscaping };

    private readonly ProtoDb _db;
    private readonly SemaphoreSlim _gate = new(1, 1);

    /// <summary>Готовый TSV по имени: читают таблицы все клиенты, а меняются они редко.</summary>
    private readonly ConcurrentDictionary<string, Lazy<string>> _tsv = new();
    private const int MaxCached = 32;
    private const int MaxCachedChars = 1024 * 1024;

    public TableStore(ProtoDb db)
    {
        _db = db;
        using SqliteConnection c = db.Open();
        ProtoDb.Execute(c, """
            CREATE TABLE IF NOT EXISTS tables (
                name TEXT PRIMARY KEY,
                grid TEXT NOT NULL,
                updated INTEGER NOT NULL
            );
            """);
    }

    [GeneratedRegex("^[A-Za-z0-9_-]{1,64}$")]
    private static partial Regex NamePattern();

    [GeneratedRegex("[\t\r\n]+")]
    private static partial Regex Breaks();

    public static bool IsValidName(string? name) => name is not null && NamePattern().IsMatch(name);

    public List<string> Names()
    {
        var names = new List<string>();
        using SqliteConnection c = _db.Open();
        using SqliteCommand cmd = ProtoDb.Command(c, "SELECT name FROM tables ORDER BY name");
        using SqliteDataReader reader = cmd.ExecuteReader();
        while (reader.Read()) names.Add(reader.GetString(0));
        return names;
    }

    /// <summary>Сетка таблицы или null, если таблицы нет.</summary>
    public List<List<string>>? Load(string name)
    {
        using SqliteConnection c = _db.Open();
        using SqliteCommand cmd = ProtoDb.Command(c, "SELECT grid FROM tables WHERE name = $n", ("$n", name));
        return cmd.ExecuteScalar() is string json ? JsonSerializer.Deserialize<List<List<string>>>(json) : null;
    }

    /// <summary>TSV: прямоугольная сетка, табуляции и переводы строк в ячейках заменены пробелом. Нет таблицы — пусто.</summary>
    public string Tsv(string name)
    {
        if (_tsv.TryGetValue(name, out Lazy<string>? ready)) return ready.Value;
        // имена несуществующих таблиц присылает кто угодно — в памяти они не остаются
        if (!Exists(name)) return string.Empty;
        if (_tsv.Count >= MaxCached) _tsv.Clear();
        Lazy<string> entry = _tsv.GetOrAdd(name, n => new Lazy<string>(() => BuildTsv(n)));
        bool keep = false;
        try
        {
            string text = entry.Value;
            keep = text.Length <= MaxCachedChars;
            return text;
        }
        finally
        {
            // Lazy запоминает и ошибку, а большая таблица осталась бы в памяти навсегда
            if (!keep) _tsv.TryRemove(new KeyValuePair<string, Lazy<string>>(name, entry));
        }
    }

    private bool Exists(string name)
    {
        using SqliteConnection c = _db.Open();
        using SqliteCommand cmd = ProtoDb.Command(c, "SELECT 1 FROM tables WHERE name = $n", ("$n", name));
        return cmd.ExecuteScalar() is not null;
    }

    private string BuildTsv(string name)
    {
        List<List<string>>? grid = Load(name);
        if (grid is null || grid.Count == 0) return string.Empty;
        int width = Width(grid);
        var sb = new StringBuilder();
        for (int r = 0; r < grid.Count; r++)
        {
            if (r > 0) sb.Append('\n');
            for (int col = 0; col < width; col++)
            {
                if (col > 0) sb.Append('\t');
                if (col < grid[r].Count) sb.Append(Breaks().Replace(grid[r][col] ?? "", " "));
            }
        }
        return sb.ToString();
    }

    /// <summary>Изменить таблицу и сохранить, если изменение не вернуло ошибку. Новая таблица создаётся, только если в ней что-то появилось.</summary>
    public async Task<TableResult> EditAsync(string name, Func<List<List<string>>, TableResult> change)
    {
        await _gate.WaitAsync();
        try
        {
            List<List<string>>? existing = Load(name);
            List<List<string>> grid = existing ?? [];
            TableResult result = change(grid);
            if (result.Ok && (existing is not null || grid.Count > 0) && !Save(name, grid)) return TableResult.Fail(TooBig);
            return result;
        }
        finally { _gate.Release(); }
    }

    /// <summary>Заменить таблицу целиком (перенос данных); false — таблица слишком большая, прежняя цела.</summary>
    public async Task<bool> ReplaceAsync(string name, List<List<string>> grid)
    {
        await _gate.WaitAsync();
        try { return Save(name, grid); }
        finally { _gate.Release(); }
    }

    public static List<List<string>> ParseTsv(string text)
    {
        var grid = new List<List<string>>();
        string[] lines = text.Replace("\r\n", "\n").Split('\n');
        int count = lines.Length;
        while (count > 0 && lines[count - 1].Length == 0) count--;
        for (int i = 0; i < count; i++) grid.Add([.. lines[i].Split('\t')]);
        return grid;
    }

    public static int Width(List<List<string>> grid)
    {
        int width = 0;
        foreach (List<string> row in grid) width = Math.Max(width, row.Count);
        return width;
    }

    private bool Save(string name, List<List<string>> grid)
    {
        string json = JsonSerializer.Serialize(grid, GridJson);
        if (json.Length > MaxTableChars) return false;
        using SqliteConnection c = _db.Open();
        ProtoDb.Execute(c, """
            INSERT INTO tables (name, grid, updated) VALUES ($n, $g, $t)
            ON CONFLICT (name) DO UPDATE SET grid = excluded.grid, updated = excluded.updated
            """, ("$n", name), ("$g", json), ("$t", DateTimeOffset.UtcNow.ToUnixTimeSeconds()));
        _tsv.TryRemove(name, out _);
        return true;
    }
}

/// <summary>Ответ на изменение: {ok, error?, missing?, deleted?}.</summary>
public sealed record TableResult(bool Ok, string? Error = null, bool? Missing = null, bool? Deleted = null)
{
    public static readonly TableResult Done = new(true);

    public static TableResult Fail(string error) => new(false, error);
}
