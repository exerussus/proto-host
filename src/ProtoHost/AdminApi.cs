using System.IO.Compression;
using ProtoHost.Contracts;

namespace ProtoHost;

/// <summary>Админ-API (/admin/…) для утилиты ph. Доступ — заголовок Authorization: Bearer &lt;админ-ключ&gt;.</summary>
public static class AdminApi
{
    public static void Map(WebApplication app)
    {
        RouteGroupBuilder admin = app.MapGroup("/admin").AddEndpointFilter(async (ctx, next) =>
        {
            var guard = ctx.HttpContext.RequestServices.GetRequiredService<AdminGuard>();
            string? header = ctx.HttpContext.Request.Headers.Authorization;
            string key = header is not null && header.StartsWith("Bearer ", StringComparison.Ordinal) ? header[7..].Trim() : "";
            if (!guard.Check(key))
            {
                await Task.Delay(1000);
                return Results.Json(new ErrorResponse { Error = "неверный админ-ключ" }, JsonDefaults.Options, statusCode: 401);
            }
            return await next(ctx);
        });

        admin.MapGet("/status", (Supervisor s) => Results.Json(s.Status(), JsonDefaults.Options));

        admin.MapPost("/modules/{id}/deploy", async (string id, HttpRequest request, Supervisor s, CancellationToken token)
            => Results.Json(await s.DeployAsync(id, request.Body, token), JsonDefaults.Options));

        admin.MapPost("/modules/{id}/on", async (string id, Supervisor s) => Results.Json(await s.SetEnabledAsync(id, true), JsonDefaults.Options));
        admin.MapPost("/modules/{id}/off", async (string id, Supervisor s) => Results.Json(await s.SetEnabledAsync(id, false), JsonDefaults.Options));
        admin.MapPost("/modules/{id}/restart", async (string id, Supervisor s) => Results.Json(await s.RestartAsync(id), JsonDefaults.Options));
        admin.MapPost("/modules/{id}/rollback", async (string id, Supervisor s) => Results.Json(await s.RollbackAsync(id), JsonDefaults.Options));

        admin.MapDelete("/modules/{id}", async (string id, Supervisor s) =>
        {
            await s.RemoveAsync(id);
            return Results.Json(new { ok = true }, JsonDefaults.Options);
        });

        admin.MapGet("/modules/{id}/logs", (string id, int? lines, Supervisor s)
            => Results.Text(s.Get(id).Log.Tail(lines ?? 200), "text/plain; charset=utf-8"));

        admin.MapPut("/modules/{id}/domains", async (string id, string[] domains, Supervisor s)
            => Results.Json(await s.SetDomainsAsync(id, domains), JsonDefaults.Options));

        admin.MapGet("/modules/{id}/secrets", (string id, Supervisor s) => Results.Json(s.SecretNames(id), JsonDefaults.Options));

        admin.MapPut("/modules/{id}/secrets", async (string id, Dictionary<string, string> changes, Supervisor s)
            => Results.Json(await s.SetSecretsAsync(id, changes), JsonDefaults.Options));

        admin.MapGet("/modules/{id}/backup", async (string id, HttpContext http, Supervisor s) =>
        {
            string file = s.CreateBackupFile(id);
            try
            {
                http.Response.ContentType = "application/zip";
                http.Response.ContentLength = new FileInfo(file).Length;
                await http.Response.SendFileAsync(file);
            }
            finally { File.Delete(file); }
        });

        admin.MapPost("/self-update", async (HttpRequest request, SelfUpdate update, CancellationToken token)
            => Results.Json(new { ok = true, release = await update.ApplyAsync(request.Body, token) }, JsonDefaults.Options));
    }
}

/// <summary>Сверка админ-ключа с хешем в host.json; файл перечитывается при изменении (смена ключа без перезапуска).</summary>
public sealed class AdminGuard(HostPaths paths)
{
    private readonly object _sync = new();
    private DateTime _stamp;
    private string _hash = "";

    public bool Check(string key)
    {
        lock (_sync)
        {
            DateTime stamp = File.Exists(paths.Config) ? File.GetLastWriteTimeUtc(paths.Config) : default;
            if (stamp != _stamp)
            {
                _hash = JsonFile.Read<HostConfig>(paths.Config)?.AdminKeyHash ?? "";
                _stamp = stamp;
            }
            return AdminKey.Check(key, _hash);
        }
    }
}

/// <summary>
/// Самообновление: zip с новой сборкой → /opt/proto-host/releases/&lt;время&gt;, ссылка current переключается,
/// хост завершается, systemd поднимает новую версию. Держит 3 последних выпуска.
/// </summary>
public sealed class SelfUpdate(IHostApplicationLifetime lifetime, ILogger<SelfUpdate> log)
{
    public async Task<string> ApplyAsync(Stream zip, CancellationToken token)
    {
        if (OperatingSystem.IsWindows()) throw new HostException("самообновление работает только на Linux");

        string appDir = Path.GetFullPath(HostPaths.AppDir).TrimEnd('/');
        string releases = Path.GetDirectoryName(appDir)!;
        if (Path.GetFileName(releases) != "releases")
            throw new HostException("хост запущен не из /opt/proto-host/releases — обновите установщиком");
        string baseDir = Path.GetDirectoryName(releases)!;

        string name = DateTime.UtcNow.ToString("yyyyMMddHHmmss");
        string target = Path.Combine(releases, name);
        string archive = target + ".zip";
        try
        {
            await using (FileStream file = File.Create(archive)) await zip.CopyToAsync(file, token);
            try { ZipFile.ExtractToDirectory(archive, target); }
            catch (InvalidDataException) { throw new HostException("это не zip-архив"); }
        }
        finally
        {
            if (File.Exists(archive)) File.Delete(archive);
        }

        foreach (string exe in new[] { "ProtoHost", "ph" })
        {
            string path = Path.Combine(target, exe);
            if (!File.Exists(path))
            {
                Directory.Delete(target, recursive: true);
                throw new HostException($"в архиве нет файла {exe} — нужна папка сборки для linux-x64");
            }
            File.SetUnixFileMode(path, File.GetUnixFileMode(path) | UnixFileMode.UserExecute | UnixFileMode.GroupExecute | UnixFileMode.OtherExecute);
        }

        // ссылку переключает ln -sfn: File.Move по ссылке на папку на Linux ненадёжен
        string link = Path.Combine(baseDir, "current");
        using (var ln = System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo("ln") { ArgumentList = { "-sfn", target, link } })
                        ?? throw new HostException("не удалось запустить ln"))
        {
            await ln.WaitForExitAsync(token);
            if (ln.ExitCode != 0) throw new HostException("не удалось переключить ссылку current");
        }

        foreach (string old in Directory.GetDirectories(releases).OrderDescending(StringComparer.Ordinal).Skip(3))
            if (!string.Equals(Path.GetFullPath(old).TrimEnd('/'), appDir, StringComparison.Ordinal))
                Directory.Delete(old, recursive: true);

        log.LogInformation("самообновление: выпуск {Name}, перезапуск", name);
        _ = Task.Run(async () =>
        {
            await Task.Delay(1500);
            lifetime.StopApplication();
        });
        return name;
    }
}
