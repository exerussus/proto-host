using Microsoft.AspNetCore.StaticFiles;

namespace ProtoHost;

/// <summary>
/// Статика модуля по /m/&lt;id&gt;/www/…: index.html по умолчанию, сжатые сборки Unity WebGL (.br/.gz)
/// отдаются с Content-Encoding и типом внутреннего файла.
/// </summary>
public static class StaticServer
{
    private static readonly FileExtensionContentTypeProvider Types = CreateTypes();

    private static FileExtensionContentTypeProvider CreateTypes()
    {
        var types = new FileExtensionContentTypeProvider();
        types.Mappings[".wasm"] = "application/wasm";
        types.Mappings[".data"] = "application/octet-stream";
        types.Mappings[".unityweb"] = "application/octet-stream";
        types.Mappings[".symbols.json"] = "application/json";
        return types;
    }

    public static void Use(WebApplication app)
    {
        app.Use(async (http, next) =>
        {
            string? path = http.Request.Path.Value;
            if (path is null || !path.StartsWith("/m/", StringComparison.Ordinal) || !(HttpMethods.IsGet(http.Request.Method) || HttpMethods.IsHead(http.Request.Method))
                || http.RequestServices.GetRequiredService<Supervisor>().IsModuleDomain(http.Request.Host.Host))
            {
                await next();
                return;
            }

            string rest = path[3..];
            int slash = rest.IndexOf('/');
            string id = slash < 0 ? rest : rest[..slash];
            string sub = slash < 0 ? "" : rest[(slash + 1)..];
            if (sub != "www" && !sub.StartsWith("www/", StringComparison.Ordinal))
            {
                await next();
                return;
            }

            var supervisor = http.RequestServices.GetRequiredService<Supervisor>();
            if (!supervisor.TryGetStaticRoot(id, out string root))
            {
                await next();
                return;
            }

            if (sub == "www")
            {
                http.Response.Redirect($"/m/{id}/www/{http.Request.QueryString}");
                return;
            }

            await ServeAsync(http, root, Uri.UnescapeDataString(sub[4..]));
        });
    }

    private static async Task ServeAsync(HttpContext http, string root, string relative)
    {
        if (relative.Length == 0 || relative.EndsWith('/')) relative += "index.html";
        string? file = ManifestReader.ResolveInside(root, relative);
        if (file is null || !File.Exists(file))
        {
            http.Response.StatusCode = StatusCodes.Status404NotFound;
            return;
        }

        string name = Path.GetFileName(file);
        string? encoding = null;
        if (name.EndsWith(".br", StringComparison.OrdinalIgnoreCase)) { encoding = "br"; name = name[..^3]; }
        else if (name.EndsWith(".gz", StringComparison.OrdinalIgnoreCase)) { encoding = "gzip"; name = name[..^3]; }

        if (!Types.TryGetContentType(name, out string? type)) type = "application/octet-stream";
        http.Response.ContentType = type;
        if (encoding is not null) http.Response.Headers.ContentEncoding = encoding;
        http.Response.Headers.CacheControl = "no-cache";
        http.Response.ContentLength = new FileInfo(file).Length;
        if (HttpMethods.IsHead(http.Request.Method)) return;
        await http.Response.SendFileAsync(file);
    }
}
