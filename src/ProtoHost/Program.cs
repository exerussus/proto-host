using System.Net;
using Microsoft.AspNetCore.HttpOverrides;
using ProtoHost;
using ProtoHost.Contracts;

var paths = new HostPaths(HostPaths.FromEnvironment());
string command = args.Length > 0 ? args[0] : "run";

switch (command)
{
    case "init":
        return Cli.Init(paths, args);
    case "admin-key":
        return Cli.AdminKeyCommand(paths, args);
    case "version":
        Console.WriteLine(typeof(Supervisor).Assembly.GetName().Version?.ToString(3));
        return 0;
    case "run":
        break;
    default:
        Cli.Help();
        return 1;
}

HostConfig? config = JsonFile.Read<HostConfig>(paths.Config);
if (config is null || string.IsNullOrEmpty(config.Domain))
{
    Console.Error.WriteLine($"Хост не настроен: нет {paths.Config}. Выполните: ProtoHost init --domain <домен>");
    return 2;
}
paths.EnsureBase();

var builder = WebApplication.CreateBuilder(new WebApplicationOptions { Args = [], ContentRootPath = paths.Root });
builder.WebHost.ConfigureKestrel(kestrel =>
{
    kestrel.Listen(IPAddress.Loopback, config.ListenPort);
    kestrel.Limits.MaxRequestBodySize = 1L << 30;
});
builder.Services.AddSingleton(paths);
builder.Services.AddSingleton(config);
builder.Services.AddSingleton<ProxyRoutes>();
builder.Services.AddSingleton<Supervisor>();
builder.Services.AddHostedService(sp => sp.GetRequiredService<Supervisor>());
builder.Services.AddHostedService<BackupService>();
builder.Services.AddSingleton<AdminGuard>();
builder.Services.AddSingleton<SelfUpdate>();
builder.Services.AddReverseProxy().LoadFromMemory([], []);

WebApplication app = builder.Build();

// Caddy на этой же машине: реальный адрес клиента и схема — из X-Forwarded-*
app.UseForwardedHeaders(new ForwardedHeadersOptions { ForwardedHeaders = ForwardedHeaders.XForwardedFor | ForwardedHeaders.XForwardedProto });

app.Use(async (http, next) =>
{
    try
    {
        await next();
    }
    catch (HostException e)
    {
        if (http.Response.HasStarted) throw;
        http.Response.Clear();
        await Results.Json(new ErrorResponse { Error = e.Message }, JsonDefaults.Options, statusCode: e.Status).ExecuteAsync(http);
    }
});

StaticServer.Use(app);

app.MapGet("/", (HostConfig c) => Results.Text($"proto-host · {c.PublicUrl}", "text/plain; charset=utf-8"));
app.MapGet("/healthz", () => Results.Text("ok"));
// Caddy спрашивает перед выпуском сертификата по запросу (on_demand_tls): 200 — домен наш, иначе — нет
app.MapGet("/internal/tls-ask", (string? domain, Supervisor s) => s.IsKnownDomain(domain) ? Results.Ok() : Results.NotFound());
AdminApi.Map(app);
app.MapReverseProxy();

app.Run();
return 0;
