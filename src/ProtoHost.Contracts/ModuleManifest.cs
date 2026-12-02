namespace ProtoHost.Contracts;

/// <summary>module.json в корне выкладываемой папки модуля.</summary>
public sealed class ModuleManifest
{
    public const string FileName = "module.json";

    /// <summary>
    /// Совпадает с id в ph deploy: латиница в нижнем регистре, цифры, дефис. Пусто — модуль универсальный:
    /// один и тот же можно выкатить под разными id (у каждого свои данные и секреты).
    /// </summary>
    public string Id { get; set; } = "";

    public string Name { get; set; } = "";

    /// <summary>Исполняемый файл относительно папки модуля (собранный под linux-x64).</summary>
    public string Cmd { get; set; } = "";

    public string[] Args { get; set; } = [];

    /// <summary>Лимит памяти: при превышении хост перезапускает модуль.</summary>
    public int MemoryMb { get; set; } = 256;

    /// <summary>Папка со статикой (например WebGL-сборка), раздаётся по /m/&lt;id&gt;/www/. null — нет.</summary>
    public string? Static { get; set; }
}
