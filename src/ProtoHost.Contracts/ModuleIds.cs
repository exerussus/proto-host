using System.Text.Json;
using System.Text.RegularExpressions;

namespace ProtoHost.Contracts;

public static partial class ModuleIds
{
    [GeneratedRegex("^[a-z0-9][a-z0-9-]{0,31}$")]
    private static partial Regex Pattern();

    public static bool IsValid(string? id) => id is not null && Pattern().IsMatch(id);

    public const string Rule = "id: латиница в нижнем регистре, цифры и дефис, до 32 символов";
}

public static class JsonDefaults
{
    public static readonly JsonSerializerOptions Options = new(JsonSerializerDefaults.Web) { WriteIndented = true };
}
