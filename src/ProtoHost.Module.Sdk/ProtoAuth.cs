using System.Security.Cryptography;
using System.Text;
using Microsoft.AspNetCore.Builder;
using Microsoft.AspNetCore.Http;
using Microsoft.AspNetCore.Mvc;
using Microsoft.Extensions.DependencyInjection;

namespace ProtoHost.Module;

public sealed record AnonLoginRequest(string DeviceId);

public sealed record LoginResult(string Token, string PlayerId);

/// <summary>
/// Вход. Анонимный: клиент присылает свой случайный deviceId (16–128 символов), получает токен;
/// id игрока — хеш deviceId («anon:…»). Защищённые эндпоинты помечаются <see cref="RequirePlayer{TBuilder}"/>.
/// </summary>
public static class ProtoAuth
{
    private const string PlayerItem = "proto.player";

    /// <summary>Вход открыт всем, а тело читается в память до проверок — больше deviceId со служебным ему не нужно.</summary>
    private const int MaxLoginBody = 4 * 1024;

    public static WebApplication MapProtoAuth(this WebApplication app)
    {
        app.MapPost("/auth/anon", (AnonLoginRequest request, PlayerTokens tokens) =>
        {
            if (request.DeviceId is not { Length: >= 16 and <= 128 })
                return Results.Json(new { error = "deviceId: от 16 до 128 символов" }, statusCode: 400);

            string playerId = "anon:" + Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(request.DeviceId)))[..24].ToLowerInvariant();
            return Results.Json(new LoginResult(tokens.Issue(playerId), playerId));
        }).WithMetadata(new RequestSizeLimitAttribute(MaxLoginBody));
        return app;
    }

    /// <summary>Пускать только с действующим токеном (Authorization: Bearer …); id игрока — <see cref="PlayerId"/>.</summary>
    public static TBuilder RequirePlayer<TBuilder>(this TBuilder builder) where TBuilder : IEndpointConventionBuilder
        => builder.AddEndpointFilter(async (context, next) =>
        {
            HttpContext http = context.HttpContext;
            string? header = http.Request.Headers.Authorization;
            if (header is null || !header.StartsWith("Bearer ", StringComparison.Ordinal))
                return Results.Json(new { error = "нужен вход" }, statusCode: 401);

            string? player = http.RequestServices.GetRequiredService<PlayerTokens>().Validate(header[7..].Trim());
            if (player is null) return Results.Json(new { error = "вход устарел, войдите заново" }, statusCode: 401);

            http.Items[PlayerItem] = player;
            return await next(context);
        });

    public static string PlayerId(this HttpContext http)
        => http.Items[PlayerItem] as string ?? throw new InvalidOperationException("эндпоинт без RequirePlayer()");
}
