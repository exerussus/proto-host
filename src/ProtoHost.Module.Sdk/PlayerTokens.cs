using System.Globalization;
using System.Security.Cryptography;
using System.Text;

namespace ProtoHost.Module;

/// <summary>
/// Токены игроков: «полезная часть.подпись», HMAC-SHA256 ключом модуля (DataDir/token.key, создаётся сам).
/// Полезная часть — id игрока и срок. Смена ключа (удалить файл) разлогинивает всех.
/// </summary>
public sealed class PlayerTokens
{
    private readonly byte[] _key;

    public PlayerTokens(ModuleContext context)
    {
        string file = Path.Combine(context.DataDir, "token.key");
        if (File.Exists(file) && File.ReadAllBytes(file) is { Length: 32 } existing) _key = existing;
        else
        {
            _key = RandomNumberGenerator.GetBytes(32);
            File.WriteAllBytes(file, _key);
        }
    }

    public TimeSpan Lifetime { get; set; } = TimeSpan.FromDays(30);

    public string Issue(string playerId)
    {
        long expires = DateTimeOffset.UtcNow.Add(Lifetime).ToUnixTimeSeconds();
        string payload = Base64Url.Encode(Encoding.UTF8.GetBytes($"{playerId}|{expires.ToString(CultureInfo.InvariantCulture)}"));
        return payload + "." + Sign(payload);
    }

    /// <summary>Id игрока или null (подделка, срок вышел, мусор).</summary>
    public string? Validate(string? token)
    {
        if (string.IsNullOrEmpty(token)) return null;
        int dot = token.IndexOf('.');
        if (dot <= 0 || dot == token.Length - 1) return null;

        string payload = token[..dot];
        byte[] expected = Encoding.ASCII.GetBytes(Sign(payload));
        byte[] actual = Encoding.ASCII.GetBytes(token[(dot + 1)..]);
        if (expected.Length != actual.Length || !CryptographicOperations.FixedTimeEquals(expected, actual)) return null;

        string text;
        try { text = Encoding.UTF8.GetString(Base64Url.Decode(payload)); }
        catch (FormatException) { return null; }

        int bar = text.LastIndexOf('|');
        if (bar <= 0 || !long.TryParse(text[(bar + 1)..], NumberStyles.Integer, CultureInfo.InvariantCulture, out long expires)) return null;
        if (DateTimeOffset.UtcNow.ToUnixTimeSeconds() > expires) return null;
        return text[..bar];
    }

    private string Sign(string payload) => Base64Url.Encode(HMACSHA256.HashData(_key, Encoding.ASCII.GetBytes(payload)));
}

internal static class Base64Url
{
    public static string Encode(byte[] bytes) => Convert.ToBase64String(bytes).TrimEnd('=').Replace('+', '-').Replace('/', '_');

    public static byte[] Decode(string text)
    {
        string s = text.Replace('-', '+').Replace('_', '/');
        s += (s.Length % 4) switch { 2 => "==", 3 => "=", 0 => "", _ => throw new FormatException() };
        return Convert.FromBase64String(s);
    }
}
