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
        private readonly string _deviceId;
        private string _token;
        private int _session;

        /// <param name="server">Адрес сервера: https://api.example.com:8443.</param>
        /// <param name="module">Имя модуля.</param>
        /// <param name="deviceId">Свой постоянный id игрока (16–128 символов) вместо случайного из PlayerPrefs. Нужен,
        /// если хранилище не переживает смену адреса страницы (WebGL).</param>
        public ProtoClient(string server, string module, string deviceId = null)
        {
            if (string.IsNullOrWhiteSpace(server)) throw new ArgumentException("не задан адрес сервера", nameof(server));
            if (string.IsNullOrWhiteSpace(module)) throw new ArgumentException("не задан модуль", nameof(module));
            if (deviceId != null && (deviceId.Length < 16 || deviceId.Length > 128)) throw new ArgumentException("deviceId: от 16 до 128 символов", nameof(deviceId));
            _deviceId = deviceId;
            BaseUrl = server.TrimEnd('/') + "/m/" + module;
            // у своего deviceId — свой токен: иначе после смены игрока действовал бы вход прежнего
            _tokenKey = "protohost.token." + BaseUrl + (deviceId == null ? "" : "#" + Hash128.Compute(deviceId));
            _token = PlayerPrefs.GetString(_tokenKey, null);
            PlayerId = PlayerPrefs.GetString(_tokenKey + ".player", null);
        }

        public string BaseUrl { get; }
        public string PlayerId { get; private set; }

        /// <summary>id, по которому сервер узнаёт игрока. Это его личность: кто знает id, тот войдёт под ним. Сохраните,
        /// чтобы перенести игрока (новый адрес страницы, другое устройство), и передайте в конструктор.</summary>
        public string DeviceId => _deviceId ?? LoadDeviceId();

        public bool IsLoggedIn => !string.IsNullOrEmpty(_token);
        public int TimeoutSeconds { get; set; } = 15;

        // -- вход ------------------------------------------------------------

        public async Awaitable LoginAnonymous() => await Login(_session);

        private async Awaitable Login(int session)
        {
            string body = JsonUtility.ToJson(new AnonLogin { deviceId = DeviceId });
            Response r = await Send("POST", "/auth/anon", body, "application/json", auth: false);
            r.ThrowIfFailed();
            LoginResult result = null;
            try { result = JsonUtility.FromJson<LoginResult>(r.Text); }
            catch (ArgumentException) { }
            // вместо модуля могла ответить чужая страница (портал Wi-Fi, прокси) — рабочий токен не затирать
            if (string.IsNullOrEmpty(result?.token) || string.IsNullOrEmpty(result.playerId))
                throw new ProtoHostException("вход: непонятный ответ сервера", r.Code, r.Url);
            // пока шёл запрос, вызвали Logout
            if (session != _session) throw new OperationCanceledException("вход отменён: выполнен выход");
            _token = result.token;
            PlayerId = result.playerId;
            PlayerPrefs.SetString(_tokenKey, _token);
            PlayerPrefs.SetString(_tokenKey + ".player", PlayerId);
            PlayerPrefs.Save();
        }

        public void Logout()
        {
            _session++;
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

        /// <summary>Тело и ответ — классы или структуры с [Serializable] (ограничения JsonUtility).</summary>
        public async Awaitable<T> PostJson<T>(string path, object body)
        {
            // JsonUtility для таких типов молча отдаёт {}
            if (body == null || body is System.Collections.IEnumerable || !(body is UnityEngine.Object || body.GetType().IsSerializable))
                throw new ArgumentException("нужен класс или структура с [Serializable]; словари, списки и анонимные типы JsonUtility не пишет", nameof(body));
            string text = await Post(path, JsonUtility.ToJson(body));
            return JsonUtility.FromJson<T>(text);
        }

        // -- ключ-значение игрока ------------------------------------------

        /// <summary>Значение или null, если ключа нет.</summary>
        public async Awaitable<string> KvGet(string key)
        {
            Response r = await Call("GET", "/kv/me/" + Uri.EscapeDataString(key), null, null);
            if (r.IsMissingKey) return null;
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
            if (r.IsMissingKey) return null;
            r.ThrowIfFailed();
            return r.Text;
        }

        // -- транспорт -------------------------------------------------------

        private async Awaitable<Response> Call(string method, string path, string body, string contentType)
        {
            // выход во время запроса отменяет и повторный вход после 401
            int session = _session;
            if (!IsLoggedIn) await Login(session);
            Response r = await Send(method, path, body, contentType, auth: true);
            if (r.Code != 401) return r;

            if (session != _session) throw new OperationCanceledException("запрос отменён: выполнен выход");
            await Login(session);
            return await Send(method, path, body, contentType, auth: true);
        }

        private async Awaitable<Response> Send(string method, string path, string body, string contentType, bool auth)
        {
            // без «/» путь приклеился бы к имени модуля, и запрос с токеном ушёл бы другому
            if (!path.StartsWith("/", StringComparison.Ordinal)) path = "/" + path;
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

        private static string LoadDeviceId()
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

            /// <summary>404 самого модуля — «ключа нет». 404 с {"error": …} отвечает хост: модуля нет или он выключен, и
            /// принять это за пустое сохранение нельзя.</summary>
            public bool IsMissingKey => Code == 404 && string.IsNullOrEmpty(HostError());

            public void ThrowIfFailed()
            {
                if (Error == null && Code >= 200 && Code < 300) return;
                string message = Code == 0 ? $"сервер недоступен ({Error})" : $"{Code}: {ErrorText()}";
                throw new ProtoHostException(message, Code, Url);
            }

            private string ErrorText()
            {
                if (string.IsNullOrEmpty(Text)) return Error ?? "ошибка";
                string e = HostError();
                if (!string.IsNullOrEmpty(e)) return e;
                return Text.Length > 200 ? Text.Substring(0, 200) : Text;
            }

            private string HostError()
            {
                if (string.IsNullOrEmpty(Text)) return null;
                try { return JsonUtility.FromJson<ErrorBody>(Text)?.error; }
                catch (ArgumentException) { return null; }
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
