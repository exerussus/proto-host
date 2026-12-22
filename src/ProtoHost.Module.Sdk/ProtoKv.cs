using Microsoft.AspNetCore.Builder;
using Microsoft.AspNetCore.Http;
using Microsoft.AspNetCore.Routing;

namespace ProtoHost.Module;

/// <summary>
/// Ключ-значение по HTTP:
/// GET/PUT/DELETE /kv/me/{key} — данные игрока (нужен вход); GET /kv/me — список ключей;
/// GET /kv/global/{key} — общие данные только на чтение (пишет сам модуль через <see cref="KvStore"/>).
/// </summary>
public static class ProtoKv
{
    public static WebApplication MapProtoKv(this WebApplication app)
    {
        RouteGroupBuilder me = app.MapGroup("/kv/me").RequirePlayer();

        me.MapGet("/", (HttpContext http, KvStore kv) => Results.Json(kv.Keys(KvStore.PlayerScope(http.PlayerId()))));

        me.MapGet("/{key}", (string key, HttpContext http, KvStore kv) =>
        {
            if (!KvStore.IsValidKey(key)) return BadKey();
            return kv.Get(KvStore.PlayerScope(http.PlayerId()), key) is { } value
                ? Results.Text(value, "text/plain; charset=utf-8")
                : Results.NotFound();
        });

        me.MapPut("/{key}", async (string key, HttpContext http, KvStore kv) =>
        {
            if (!KvStore.IsValidKey(key)) return BadKey();
            using var reader = new StreamReader(http.Request.Body);
            var buffer = new char[KvStore.MaxValueChars + 1];
            int read = await reader.ReadBlockAsync(buffer, 0, buffer.Length);
            if (read > KvStore.MaxValueChars) return Results.Json(new { error = "значение длиннее 64 КБ" }, statusCode: 413);
            return kv.SetLimited(KvStore.PlayerScope(http.PlayerId()), key, new string(buffer, 0, read), KvStore.MaxPlayerBytes)
                ? Results.NoContent()
                : Results.Json(new { error = "у игрока больше 1 МБ данных" }, statusCode: 413);
        });

        me.MapDelete("/{key}", (string key, HttpContext http, KvStore kv) =>
        {
            if (!KvStore.IsValidKey(key)) return BadKey();
            kv.Delete(KvStore.PlayerScope(http.PlayerId()), key);
            return Results.NoContent();
        });

        app.MapGet("/kv/global/{key}", (string key, KvStore kv) =>
        {
            if (!KvStore.IsValidKey(key)) return BadKey();
            return kv.Get(KvStore.Global, key) is { } value ? Results.Text(value, "text/plain; charset=utf-8") : Results.NotFound();
        });

        return app;
    }

    private static IResult BadKey() => Results.Json(new { error = "ключ: латиница, цифры, . _ -, до 64 символов" }, statusCode: 400);
}
