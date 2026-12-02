using System.Text;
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

    private readonly ProtoDb _db;
    private readonly SemaphoreSlim _gate = new(1, 1);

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

    /// <summary>Изменить таблицу (нет — создаётся пустая) и сохранить, если изменение не вернуло ошибку.</summary>
    public async Task<TableResult> EditAsync(string name, Func<List<List<string>>, TableResult> change)
    {
        await _gate.WaitAsync();
        try
        {
            List<List<string>> grid = Load(name) ?? [];
            TableResult result = change(grid);
            if (result.Ok) Save(name, grid);
            return result;
        }
        finally { _gate.Release(); }
    }

    /// <summary>Заменить таблицу целиком (перенос данных).</summary>
    public async Task ReplaceAsync(string name, List<List<string>> grid)
    {
        await _gate.WaitAsync();
        try { Save(name, grid); }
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

    private void Save(string name, List<List<string>> grid)
    {
        string json = JsonSerializer.Serialize(grid);
        if (json.Length > MaxTableChars) throw new InvalidOperationException("таблица больше 8 МБ");
        using SqliteConnection c = _db.Open();
        ProtoDb.Execute(c, """
            INSERT INTO tables (name, grid, updated) VALUES ($n, $g, $t)
            ON CONFLICT (name) DO UPDATE SET grid = excluded.grid, updated = excluded.updated
            """, ("$n", name), ("$g", json), ("$t", DateTimeOffset.UtcNow.ToUnixTimeSeconds()));
    }
}

/// <summary>Ответ на изменение: {ok, error?, missing?, deleted?}.</summary>
public sealed record TableResult(bool Ok, string? Error = null, bool? Missing = null, bool? Deleted = null)
{
    public static readonly TableResult Done = new(true);

    public static TableResult Fail(string error) => new(false, error);
}
