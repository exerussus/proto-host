using System.Text.RegularExpressions;

namespace ProtoHost.Contracts;

/// <summary>Свой домен модуля: имя хоста без схемы, порта и пути, в нижнем регистре.</summary>
public static partial class ModuleDomains
{
    [GeneratedRegex("^(?=.{1,253}$)([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\\.)+[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$")]
    private static partial Regex Pattern();

    /// <summary>Привести к виду домена (нижний регистр, без точки в конце); null — не домен.</summary>
    public static string? Normalize(string? value)
    {
        if (string.IsNullOrWhiteSpace(value)) return null;
        string d = value.Trim().TrimEnd('.').ToLowerInvariant();
        return Pattern().IsMatch(d) ? d : null;
    }

    public const string Rule = "домен: имя вида app.example.com — без https://, порта и пути";
}
