using System;
using System.Text;
using UnityEngine;
using UnityEngine.Networking;

namespace Exerussus.ProtoHost
{
    /// <summary>
    /// Клиент одного модуля proto-host: https://сервер/m/&lt;модуль&gt;. Вход анонимный (id устройства в PlayerPrefs),
    /// токен хранится там же; на 401 клиент сам перелогинивается один раз. Работает в Play, десктопе и WebGL.
    /// </summary>
    public sealed class ProtoClient
    {
        private const string DeviceKey = "protohost.device";

        private readonly string _tokenKey;
        private string _token;

        public ProtoClient(string server, string module)
        {
            if (string.IsNullOrWhiteSpace(server)) throw new ArgumentException("не задан адрес сервера", nameof(server));
            if (string.IsNullOrWhiteSpace(module)) throw new ArgumentException("не задан модуль", nameof(module));
            BaseUrl = server.TrimEnd('/') + "/m/" + module;
            _tokenKey = "protohost.token." + BaseUrl;
            _token = PlayerPrefs.GetString(_tokenKey, null);
            PlayerId = PlayerPrefs.GetString(_tokenKey + ".player", null);
        }

        public string BaseUrl { get; }
        public string PlayerId { get; private set; }
        public bool IsLoggedIn => !string.IsNullOrEmpty(_token);
        public int TimeoutSeconds { get; set; } = 15;

        // -- вход ------------------------------------------------------------

        public async Awaitable LoginAnonymous()
        {
            string body = JsonUtility.ToJson(new AnonLogin { deviceId = DeviceId() });
            Response r = await Send("POST", "/auth/anon", body, "application/json", auth: false);
            r.ThrowIfFailed();
            LoginResult result = JsonUtility.FromJson<LoginResult>(r.Text);
            _token = result.token;
            PlayerId = result.playerId;
            PlayerPrefs.SetString(_tokenKey, _token);
            PlayerPrefs.SetString(_tokenKey + ".player", PlayerId);
            PlayerPrefs.Save();
        }

        public void Logout()
        {
            _token = null;
            PlayerId = null;
            PlayerPrefs.DeleteKey(_tokenKey);
            PlayerPrefs.DeleteKey(_tokenKey + ".player");
        }

        // -- запросы к модулю ------------------------------------------------

        public async Awaitable<string> Get(string path)
        {
            Response r = await Call("GET", path, null, null);
            r.ThrowIfFailed();
            return r.Text;
        }

        public async Awaitable<string> Post(string path, string json)
        {
            Response r = await Call("POST", path, json, "application/json");
            r.ThrowIfFailed();
            return r.Text;
        }

        public async Awaitable<T> PostJson<T>(string path, object body)
        {
            string text = await Post(path, JsonUtility.ToJson(body));
            return JsonUtility.FromJson<T>(text);
        }

        // -- ключ-значение игрока ------------------------------------------

        /// <summary>Значение или null, если ключа нет.</summary>
        public async Awaitable<string> KvGet(string key)
        {
            Response r = await Call("GET", "/kv/me/" + Uri.EscapeDataString(key), null, null);
            if (r.Code == 404) return null;
            r.ThrowIfFailed();
            return r.Text;
        }

        public async Awaitable KvSet(string key, string value)
        {
            Response r = await Call("PUT", "/kv/me/" + Uri.EscapeDataString(key), value ?? string.Empty, "text/plain; charset=utf-8");
            r.ThrowIfFailed();
        }

        public async Awaitable KvDelete(string key)
        {
            Response r = await Call("DELETE", "/kv/me/" + Uri.EscapeDataString(key), null, null);
            r.ThrowIfFailed();
        }

        /// <summary>Общее значение модуля (только чтение) или null.</summary>
        public async Awaitable<string> GlobalGet(string key)
        {
            Response r = await Send("GET", "/kv/global/" + Uri.EscapeDataString(key), null, null, auth: false);
            if (r.Code == 404) return null;
            r.ThrowIfFailed();
            return r.Text;
        }

        // -- транспорт -------------------------------------------------------

        private async Awaitable<Response> Call(string method, string path, string body, string contentType)
        {
            if (!IsLoggedIn) await LoginAnonymous();
            Response r = await Send(method, path, body, contentType, auth: true);
            if (r.Code != 401) return r;

            await LoginAnonymous();
            return await Send(method, path, body, contentType, auth: true);
        }

        private async Awaitable<Response> Send(string method, string path, string body, string contentType, bool auth)
        {
            using var request = new UnityWebRequest(BaseUrl + path, method);
            request.downloadHandler = new DownloadHandlerBuffer();
            request.timeout = TimeoutSeconds;
            if (body != null)
            {
                request.uploadHandler = new UploadHandlerRaw(Encoding.UTF8.GetBytes(body));
                request.SetRequestHeader("Content-Type", contentType ?? "text/plain; charset=utf-8");
            }
            if (auth && !string.IsNullOrEmpty(_token)) request.SetRequestHeader("Authorization", "Bearer " + _token);

            await Awaitable.FromAsyncOperation(request.SendWebRequest());

            return new Response
            {
                Code = request.responseCode,
                Text = request.downloadHandler?.text,
                Error = request.result == UnityWebRequest.Result.Success ? null : request.error,
                Url = request.url,
            };
        }

        private static string DeviceId()
        {
            string id = PlayerPrefs.GetString(DeviceKey, null);
            if (string.IsNullOrEmpty(id))
            {
                id = Guid.NewGuid().ToString("N") + Guid.NewGuid().ToString("N");
                PlayerPrefs.SetString(DeviceKey, id);
                PlayerPrefs.Save();
            }
            return id;
        }

        private struct Response
        {
            public long Code;
            public string Text;
            public string Error;
            public string Url;

            public void ThrowIfFailed()
            {
                if (Error == null && Code >= 200 && Code < 300) return;
                string message = Code == 0 ? $"сервер недоступен ({Error})" : $"{Code}: {ErrorText()}";
                throw new ProtoHostException(message, Code, Url);
            }

            private string ErrorText()
            {
                if (string.IsNullOrEmpty(Text)) return Error ?? "ошибка";
                try
                {
                    ErrorBody e = JsonUtility.FromJson<ErrorBody>(Text);
                    if (!string.IsNullOrEmpty(e?.error)) return e.error;
                }
                catch (ArgumentException) { }
                return Text.Length > 200 ? Text.Substring(0, 200) : Text;
            }
        }

        [Serializable] private sealed class AnonLogin { public string deviceId; }
        [Serializable] private sealed class LoginResult { public string token; public string playerId; }
        [Serializable] private sealed class ErrorBody { public string error; }
    }

    public sealed class ProtoHostException : Exception
    {
        public ProtoHostException(string message, long code, string url) : base(message)
        {
            Code = code;
            Url = url;
        }

        /// <summary>HTTP-код; 0 — сеть или сервер недоступен.</summary>
        public long Code { get; }
        public string Url { get; }
    }
}
