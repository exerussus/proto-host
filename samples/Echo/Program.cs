using Microsoft.AspNetCore.Mvc;
using ProtoHost.Module;

// Минимальный модуль: проверка всей цепочки (выкатка → хост → Unity).
var builder = ProtoModule.CreateBuilder(args);
var app = builder.Build();
app.UseProto();
app.MapProtoAuth();
app.MapProtoKv();

app.MapGet("/", (ModuleContext module) => $"{module.Id} работает · {module.PublicUrl}");

// Ответить тем же текстом и посчитать вызовы игрока в его ключе-значении.
app.MapPost("/echo", async (HttpContext http, KvStore kv) =>
{
    using var reader = new StreamReader(http.Request.Body);
    string text = await reader.ReadToEndAsync();
    string scope = KvStore.PlayerScope(http.PlayerId());
    int count = int.TryParse(kv.Get(scope, "echo-count"), out int n) ? n + 1 : 1;
    kv.Set(scope, "echo-count", count.ToString());
    return Results.Json(new { text, count, player = http.PlayerId() });
}).RequirePlayer().WithMetadata(new RequestSizeLimitAttribute(64 * 1024)); // вход анонимный: тело — не больше 64 КБ

app.Run();
