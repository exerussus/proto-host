using Microsoft.Data.Sqlite;

namespace ProtoHost.Module;

/// <summary>
/// Ключ-значение в SQLite модуля. Область (scope): данные игрока — <see cref="PlayerScope"/>, общие — <see cref="Global"/>.
/// Значение — строка (обычно JSON) до 64 КБ.
/// </summary>
public sealed class KvStore
{
    public const int MaxValueChars = 64 * 1024;
    /// <summary>Предел на игрока: ключи, значения и по 64 байта на запись. Вход анонимный — без предела один клиент занял бы диск.</summary>
    public const int MaxPlayerBytes = 1024 * 1024;
    public const string Global = "global";

    private readonly ProtoDb _db;

    public KvStore(ProtoDb db)
    {
        _db = db;
        using SqliteConnection c = db.Open();
        ProtoDb.Execute(c, """
            CREATE TABLE IF NOT EXISTS kv (
                scope TEXT NOT NULL,
                key TEXT NOT NULL,
                value TEXT NOT NULL,
                updated INTEGER NOT NULL,
                PRIMARY KEY (scope, key)
            );
            """);
    }

    public static string PlayerScope(string playerId) => "p:" + playerId;

    public static bool IsValidKey(string? key)
        => key is { Length: > 0 and <= 64 } && key.All(ch => char.IsAsciiLetterOrDigit(ch) || ch is '.' or '_' or '-');

    public string? Get(string scope, string key)
    {
        using SqliteConnection c = _db.Open();
        using SqliteCommand cmd = ProtoDb.Command(c, "SELECT value FROM kv WHERE scope = $s AND key = $k", ("$s", scope), ("$k", key));
        return cmd.ExecuteScalar() as string;
    }

    public void Set(string scope, string key, string value)
    {
        if (value.Length > MaxValueChars) throw new ArgumentException("значение длиннее 64 КБ");
        using SqliteConnection c = _db.Open();
        ProtoDb.Execute(c, """
            INSERT INTO kv (scope, key, value, updated) VALUES ($s, $k, $v, $t)
            ON CONFLICT (scope, key) DO UPDATE SET value = excluded.value, updated = excluded.updated
            """, ("$s", scope), ("$k", key), ("$v", value), ("$t", DateTimeOffset.UtcNow.ToUnixTimeSeconds()));
    }

    /// <summary>
    /// Запись с пределом на всю область; false — места нет, ничего не изменено. Не увеличивать своё значение можно и
    /// сверх предела: иначе прежние большие сохранения перестали бы обновляться.
    /// </summary>
    public bool SetLimited(string scope, string key, string value, int maxBytes)
    {
        if (value.Length > MaxValueChars) throw new ArgumentException("значение длиннее 64 КБ");
        using SqliteConnection c = _db.Open();
        return ProtoDb.Execute(c, """
            INSERT INTO kv (scope, key, value, updated) SELECT $s, $k, $v, $t WHERE
                (SELECT COALESCE(SUM(LENGTH(CAST(value AS BLOB)) + LENGTH(key) + 64), 0)
                    FROM kv WHERE scope = $s AND key <> $k) + LENGTH(CAST($v AS BLOB)) + LENGTH($k) + 64 <= $max
                OR LENGTH(CAST($v AS BLOB)) <=
                    (SELECT LENGTH(CAST(value AS BLOB)) FROM kv WHERE scope = $s AND key = $k)
            ON CONFLICT (scope, key) DO UPDATE SET value = excluded.value, updated = excluded.updated
            """, ("$s", scope), ("$k", key), ("$v", value), ("$t", DateTimeOffset.UtcNow.ToUnixTimeSeconds()), ("$max", maxBytes)) > 0;
    }

    public bool Delete(string scope, string key)
    {
        using SqliteConnection c = _db.Open();
        return ProtoDb.Execute(c, "DELETE FROM kv WHERE scope = $s AND key = $k", ("$s", scope), ("$k", key)) > 0;
    }

    public List<string> Keys(string scope)
    {
        var keys = new List<string>();
        using SqliteConnection c = _db.Open();
        using SqliteCommand cmd = ProtoDb.Command(c, "SELECT key FROM kv WHERE scope = $s ORDER BY key", ("$s", scope));
        using SqliteDataReader reader = cmd.ExecuteReader();
        while (reader.Read()) keys.Add(reader.GetString(0));
        return keys;
    }
}
