using System.Net.Http.Headers;
using System.Net.Http.Json;
using System.Text.Json;
using ProtoHost.Contracts;

namespace Ph;

/// <summary>Вызовы админ-API хоста.</summary>
public sealed class Api : IDisposable
{
    private readonly HttpClient _http;

    public Api(PhConfig config)
    {
        _http = new HttpClient { BaseAddress = new Uri(config.Server.TrimEnd('/') + "/"), Timeout = TimeSpan.FromMinutes(15) };
        _http.DefaultRequestHeaders.Authorization = new AuthenticationHeaderValue("Bearer", config.Key);
    }

    public void Dispose() => _http.Dispose();

    public Task<T> Get<T>(string path) => Send<T>(new HttpRequestMessage(HttpMethod.Get, path));

    public Task<T> Post<T>(string path, HttpContent? content = null)
        => Send<T>(new HttpRequestMessage(HttpMethod.Post, path) { Content = content });

    public Task<T> Put<T>(string path, object body)
        => Send<T>(new HttpRequestMessage(HttpMethod.Put, path) { Content = JsonContent.Create(body, options: JsonDefaults.Options) });

    public Task<T> Delete<T>(string path) => Send<T>(new HttpRequestMessage(HttpMethod.Delete, path));

    public async Task<string> GetText(string path)
    {
        using HttpResponseMessage response = await _http.SendAsync(new HttpRequestMessage(HttpMethod.Get, path));
        await EnsureOk(response);
        return await response.Content.ReadAsStringAsync();
    }

    public async Task Download(string path, string file)
    {
        using HttpResponseMessage response = await _http.SendAsync(new HttpRequestMessage(HttpMethod.Get, path), HttpCompletionOption.ResponseHeadersRead);
        await EnsureOk(response);
        await using FileStream output = File.Create(file);
        await response.Content.CopyToAsync(output);
    }

    private async Task<T> Send<T>(HttpRequestMessage request)
    {
        using (request)
        using (HttpResponseMessage response = await _http.SendAsync(request))
        {
            await EnsureOk(response);
            return await response.Content.ReadFromJsonAsync<T>(JsonDefaults.Options)
                   ?? throw new PhException("пустой ответ сервера");
        }
    }

    private static async Task EnsureOk(HttpResponseMessage response)
    {
        if (response.IsSuccessStatusCode) return;
        string text = await response.Content.ReadAsStringAsync();
        string message;
        try { message = JsonSerializer.Deserialize<ErrorResponse>(text, JsonDefaults.Options)?.Error ?? text; }
        catch (JsonException) { message = text.Length > 300 ? text[..300] : text; }
        throw new PhException($"{(int)response.StatusCode}: {message}");
    }
}
