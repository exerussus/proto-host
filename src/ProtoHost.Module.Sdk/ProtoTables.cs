using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using Microsoft.AspNetCore.Builder;
using Microsoft.AspNetCore.Http;
using Microsoft.AspNetCore.Mvc;

namespace ProtoHost.Module;

/// <summary>
/// Таблицы по HTTP:
/// <list type="bullet">
/// <item>GET /tables?sheet=Maps или GET /tables/Maps — таблица текстом TSV (без входа); GET /tables — список таблиц.</item>
/// <item>POST /tables или /tables/{name} — JSON {token, sheet, id, row | action: delete, upsertNamed, renameColumn, deleteColumn, …}.</item>
/// <item>PUT /tables/{name} — заменить таблицу целиком телом TSV (Authorization: Bearer &lt;токен&gt;).</item>
/// </list>
/// Запись — только с токеном из секрета модуля EDITOR_TOKEN (ph secret &lt;id&gt; EDITOR_TOKEN=…).
/// </summary>
public static class ProtoTables
{
    public const string TokenSecret = "EDITOR_TOKEN";

    /// <summary>Токен команды лежит в самом теле, поэтому оно читается до проверки: предел — на одну строку таблицы.</summary>
    private const int MaxCommandBody = 2 * 1024 * 1024;

    private static readonly JsonSerializerOptions Json = new(JsonSerializerDefaults.Web);

    public sealed class Command
    {
        public string? Token { get; set; }
        public string? Sheet { get; set; }
        public string? Id { get; set; }
        public string? Action { get; set; }
        public string[]? Row { get; set; }
        public string[]? Columns { get; set; }
        public string[]? Values { get; set; }
        public string? From { get; set; }
        public string? To { get; set; }
    }

    public static WebApplication MapProtoTables(this WebApplication app)
    {
        app.MapGet("/tables", (string? sheet, TableStore store) =>
        {
            if (sheet is null) return Results.Json(store.Names());
            return TableStore.IsValidName(sheet) ? Tsv(store, sheet) : BadName();
        });

        app.MapGet("/tables/{name}", (string name, TableStore store) => TableStore.IsValidName(name) ? Tsv(store, name) : BadName());

        app.MapPost("/tables", (HttpContext http, TableStore store, ModuleContext module) => Execute(http, store, module, null))
            .WithMetadata(new RequestSizeLimitAttribute(MaxCommandBody));
        app.MapPost("/tables/{name}", (string name, HttpContext http, TableStore store, ModuleContext module) => Execute(http, store, module, name))
            .WithMetadata(new RequestSizeLimitAttribute(MaxCommandBody));

        app.MapPut("/tables/{name}", async (string name, HttpContext http, TableStore store, ModuleContext module) =>
        {
            if (!TableStore.IsValidName(name)) return BadName();
            if (!IsEditor(module, BearerOf(http))) return Results.Json(new { ok = false, error = "token" }, statusCode: 401);
            using var reader = new StreamReader(http.Request.Body, Encoding.UTF8);
            string text = await reader.ReadToEndAsync();
            List<List<string>> grid = TableStore.ParseTsv(text);
            if (!await store.ReplaceAsync(name, grid)) return Results.Json(new { ok = false, error = TableStore.TooBig }, statusCode: 413);
            return Results.Json(new { ok = true, rows = grid.Count, columns = TableStore.Width(grid) });
        });

        return app;
    }

    private static async Task<IResult> Execute(HttpContext http, TableStore store, ModuleContext module, string? routeName)
    {
        Command? command;
        try
        {
            using var reader = new StreamReader(http.Request.Body, Encoding.UTF8);
            command = JsonSerializer.Deserialize<Command>(await reader.ReadToEndAsync(), Json);
        }
        catch (JsonException) { command = null; }
        if (command is null) return Answer(TableResult.Fail("bad json"));

        if (!IsEditor(module, command.Token ?? BearerOf(http))) return Answer(TableResult.Fail("token"));

        string? name = routeName ?? command.Sheet;
        if (string.IsNullOrEmpty(name)) return Answer(TableResult.Fail("no sheet"));
        if (!TableStore.IsValidName(name)) return Answer(TableResult.Fail("bad sheet"));

        TableResult result = await store.EditAsync(name, grid => command.Action switch
        {
            "upsertNamed" => TableOps.UpsertNamed(grid, command.Id, command.Columns, command.Values),
            "renameColumn" => TableOps.RenameColumn(grid, command.From, command.To),
            "deleteColumn" => TableOps.DeleteColumn(grid, command.From),
            "delete" => TableOps.DeleteRow(grid, command.Id),
            null or "" or "upsert" => TableOps.UpsertRow(grid, command.Id, command.Row),
            _ => TableResult.Fail("unknown action"),
        });
        return Answer(result);
    }

    private static IResult Tsv(TableStore store, string name) => Results.Text(store.Tsv(name), "text/plain; charset=utf-8");

    private static IResult BadName() => Results.Json(new { ok = false, error = "имя таблицы: латиница, цифры, _ и -, до 64 символов" }, statusCode: 400);

    private static IResult Answer(TableResult r)
    {
        var body = new Dictionary<string, object> { ["ok"] = r.Ok };
        if (r.Error is not null) body["error"] = r.Error;
        if (r.Missing is not null) body["missing"] = r.Missing;
        if (r.Deleted is not null) body["deleted"] = r.Deleted;
        return Results.Json(body);
    }

    private static string? BearerOf(HttpContext http)
    {
        string? header = http.Request.Headers.Authorization;
        return header is not null && header.StartsWith("Bearer ", StringComparison.Ordinal) ? header[7..].Trim() : null;
    }

    private static bool IsEditor(ModuleContext module, string? token)
    {
        string? expected = module.Secret(TokenSecret);
        if (string.IsNullOrEmpty(expected) || string.IsNullOrEmpty(token)) return false;
        byte[] a = Encoding.UTF8.GetBytes(expected);
        byte[] b = Encoding.UTF8.GetBytes(token);
        return a.Length == b.Length && CryptographicOperations.FixedTimeEquals(a, b);
    }
}
