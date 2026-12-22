namespace ProtoHost.Module;

/// <summary>
/// Операции над сеткой таблицы: строка ищется по первой колонке начиная со второй строки (первая — заголовки),
/// новые колонки добавляются справа.
/// </summary>
public static class TableOps
{
    public static int FindRow(List<List<string>> grid, string id)
    {
        for (int r = 1; r < grid.Count; r++)
            if (grid[r].Count > 0 && grid[r][0] == id) return r;
        return -1;
    }

    public static int FindColumn(List<List<string>> grid, string name)
        => grid.Count == 0 ? -1 : grid[0].IndexOf(name);

    /// <summary>Вставить или заменить строку по ID: ячейки пишутся слева направо, лишние справа остаются.</summary>
    public static TableResult UpsertRow(List<List<string>> grid, string? id, string[]? row)
    {
        if (string.IsNullOrEmpty(id)) return TableResult.Fail("no id");
        row ??= [];
        EnsureHeader(grid);
        int r = FindRow(grid, id);
        if (r < 0)
        {
            // строка без ячеек не потеряла бы ID; с чужим ID — плодилась бы заново при каждом повторе
            if (row.Length > 0 && row[0] != id) return TableResult.Fail("row[0] != id");
            grid.Add(row.Length == 0 ? [id] : [.. row]);
            return TableResult.Done;
        }
        for (int c = 0; c < row.Length; c++) Set(grid[r], c, row[c]);
        return TableResult.Done;
    }

    /// <summary>Записать ячейки строки по именам колонок; нет колонки — добавится, нет строки — добавится.</summary>
    public static TableResult UpsertNamed(List<List<string>> grid, string? id, string[]? columns, string[]? values)
    {
        if (string.IsNullOrEmpty(id)) return TableResult.Fail("no id");
        columns ??= [];
        values ??= [];
        EnsureHeader(grid);
        int r = FindRow(grid, id);
        if (r < 0)
        {
            grid.Add([id]);
            r = grid.Count - 1;
        }
        for (int i = 0; i < columns.Length; i++)
        {
            int c = FindColumn(grid, columns[i]);
            if (c < 0)
            {
                c = TableStore.Width(grid);
                Set(grid[0], c, columns[i]);
            }
            Set(grid[r], c, i < values.Length ? values[i] ?? "" : "");
        }
        return TableResult.Done;
    }

    public static TableResult RenameColumn(List<List<string>> grid, string? from, string? to)
    {
        if (string.IsNullOrEmpty(from) || string.IsNullOrEmpty(to)) return TableResult.Fail("no column");
        int c = FindColumn(grid, from);
        if (c < 0) return new TableResult(true, Missing: true);
        if (FindColumn(grid, to) >= 0) return TableResult.Fail("exists");
        grid[0][c] = to;
        return TableResult.Done;
    }

    public static TableResult DeleteColumn(List<List<string>> grid, string? name)
    {
        if (string.IsNullOrEmpty(name)) return TableResult.Fail("no column");
        int c = FindColumn(grid, name);
        if (c < 0) return TableResult.Done;
        if (c == 0) return TableResult.Fail("id column");
        foreach (List<string> row in grid)
            if (row.Count > c) row.RemoveAt(c);
        return TableResult.Done;
    }

    public static TableResult DeleteRow(List<List<string>> grid, string? id)
    {
        if (string.IsNullOrEmpty(id)) return TableResult.Fail("no id");
        int r = FindRow(grid, id);
        if (r > 0) grid.RemoveAt(r);
        return new TableResult(true, Deleted: r > 0);
    }

    /// <summary>У пустой таблицы появляется строка заголовков с колонкой id — иначе первая запись стала бы заголовком.</summary>
    private static void EnsureHeader(List<List<string>> grid)
    {
        if (grid.Count == 0) grid.Add(["id"]);
    }

    private static void Set(List<string> row, int column, string value)
    {
        while (row.Count <= column) row.Add("");
        row[column] = value;
    }
}
