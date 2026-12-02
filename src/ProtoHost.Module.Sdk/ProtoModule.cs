using System.Net;
using Microsoft.AspNetCore.Builder;
using Microsoft.AspNetCore.Hosting;
using Microsoft.Extensions.DependencyInjection;

namespace ProtoHost.Module;

/// <summary>
/// Заготовка модуля. Типичный Program.cs:
/// <code>
/// var builder = ProtoModule.CreateBuilder(args);
/// var app = builder.Build();
/// app.UseProto();
/// app.MapProtoAuth();
/// app.MapProtoKv();
/// app.MapGet("/", () => "работает");
/// app.Run();
/// </code>
/// Хост срезает префикс /m/&lt;id&gt;: модуль видит запросы от корня.
/// </summary>
public static class ProtoModule
{
    public static WebApplicationBuilder CreateBuilder(string[] args)
    {
        ModuleContext context = ModuleContext.FromEnvironment();
        Directory.CreateDirectory(context.DataDir);

        WebApplicationBuilder builder = WebApplication.CreateBuilder(args);
        builder.WebHost.ConfigureKestrel(kestrel =>
        {
            if (context.IsHosted) kestrel.Listen(IPAddress.Loopback, context.Port);
            else kestrel.ListenLocalhost(context.Port);
        });

        builder.Services.AddSingleton(context);
        builder.Services.AddSingleton<ProtoDb>();
        builder.Services.AddSingleton<PlayerTokens>();
        builder.Services.AddSingleton<KvStore>();
        builder.Services.AddSingleton<TableStore>();
        builder.Services.AddCors(cors => cors.AddDefaultPolicy(policy => policy.AllowAnyOrigin().AllowAnyHeader().AllowAnyMethod()));
        return builder;
    }

    /// <summary>CORS для любых источников: WebGL, Telegram, WebView. Доступ к данным — по токену игрока.</summary>
    public static WebApplication UseProto(this WebApplication app)
    {
        app.UseCors();
        return app;
    }
}
