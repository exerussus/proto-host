using System;
using System.Collections.Generic;
using System.IO;
using System.Text;
using System.Threading.Tasks;

namespace Exerussus.ProtoHost.Editor
{
    /// <summary>
    /// Вызов утилиты ph из редактора (страницы и команды Nexus): выкатка модулей, публикация сайтов, статус.
    /// Ответ — JSON (ph --json). Сервер — профиль ph (ph connect / ph login); null — текущий.
    /// </summary>
    public static class PhCli
    {
        /// <summary>Путь к ph; пусто — из PATH.</summary>
        public static string Program = "";

        public readonly struct Result
        {
            public readonly int ExitCode;
            /// <summary>JSON ответа (или текст ошибки в виде {"error": …}).</summary>
            public readonly string Json;
            public readonly string Errors;

            public Result(int exitCode, string json, string errors)
            {
                ExitCode = exitCode;
                Json = json;
                Errors = errors;
            }

            public bool Ok => ExitCode == 0;
        }

        /// <summary>Любая команда ph: Run(null, "status").</summary>
        public static Result Run(string server, params string[] args) => Run(server, 600, args);

        public static Result Run(string server, int timeoutSeconds, params string[] args)
        {
            var all = new List<string>();
            if (!string.IsNullOrEmpty(server))
            {
                all.Add("-s");
                all.Add(server);
            }
            all.Add("--json");
            all.Add("--yes");
            all.AddRange(args);

            var psi = new System.Diagnostics.ProcessStartInfo(string.IsNullOrEmpty(Program) ? "ph" : Program)
            {
                UseShellExecute = false,
                RedirectStandardOutput = true,
                RedirectStandardError = true,
                CreateNoWindow = true,
                StandardOutputEncoding = Encoding.UTF8,
                StandardErrorEncoding = Encoding.UTF8,
            };
            var line = new StringBuilder();
            foreach (string a in all) line.Append(line.Length == 0 ? "" : " ").Append(Quote(a));
            psi.Arguments = line.ToString();

            try
            {
                using var p = System.Diagnostics.Process.Start(psi);
                if (p == null) return Fail("ph не запустился");
                // оба потока читаются в фоне: ожидание вывода не должно обойти срок и подвесить редактор
                Task<string> stderr = p.StandardError.ReadToEndAsync();
                Task<string> stdout = p.StandardOutput.ReadToEndAsync();
                if (!p.WaitForExit(timeoutSeconds * 1000))
                {
                    try { p.Kill(); } catch (InvalidOperationException) { }
                    return Fail("ph не уложился в " + timeoutSeconds + " с");
                }
                // вывод может держать дочерний ssh: ждать его без срока нельзя
                if (!Task.WaitAll(new Task[] { stdout, stderr }, 5000)) return Fail("ph завершился, но вывод не закрыт");
                return new Result(p.ExitCode, stdout.Result, stderr.Result);
            }
            catch (System.ComponentModel.Win32Exception e)
            {
                return Fail("не найден ph (положите ph.exe в папку из PATH): " + e.Message);
            }
        }

        private static Result Fail(string text) => new Result(-1, "{\"error\":\"" + Escape(text) + "\"}", text);

        /// <summary>Строка внутри JSON (сборка не ссылается на UnityEngine, поэтому без JsonUtility).</summary>
        private static string Escape(string text)
        {
            var sb = new StringBuilder();
            foreach (char c in text)
            {
                if (c == '"' || c == '\\') sb.Append('\\').Append(c);
                else if (c < ' ') sb.Append("\\u").Append(((int)c).ToString("x4"));
                else sb.Append(c);
            }
            return sb.ToString();
        }

        /// <summary>Аргумент командной строки по правилам Windows (кавычки, обратные косые перед кавычками).</summary>
        private static string Quote(string a)
        {
            if (a.Length > 0 && a.IndexOfAny(new[] { ' ', '\t', '"' }) < 0) return a;
            var sb = new StringBuilder("\"");
            int slashes = 0;
            foreach (char c in a)
            {
                if (c == '\\') { slashes++; continue; }
                if (c == '"') sb.Append('\\', slashes * 2 + 1).Append('"');
                else sb.Append('\\', slashes).Append(c);
                slashes = 0;
            }
            sb.Append('\\', slashes * 2).Append('"');
            return sb.ToString();
        }

        /// <summary>Опубликовать папку сайта; add — только добавить и заменить файлы (стенды vN).</summary>
        public static Result SitePublish(string server, string siteId, string folder, bool add = false)
            => add
                ? Run(server, "site", "publish", siteId, Path.GetFullPath(folder), "--add")
                : Run(server, "site", "publish", siteId, Path.GetFullPath(folder));

        /// <summary>Публикация по ключу сайта — без профиля сервера (для тех, у кого нет доступа к серверу).</summary>
        public static Result SitePublishWithKey(string hostUrl, string key, string siteId, string folder, bool add = false)
        {
            var args = new List<string> { "site", "publish", siteId, Path.GetFullPath(folder), "--key", key, "--url", hostUrl };
            if (add) args.Add("--add");
            return Run(null, args.ToArray());
        }

        public static Result SiteStatus(string server, string siteId) => Run(server, "site", "status", siteId);

        public static Result SiteDownload(string server, string siteId, string zipFile)
            => Run(server, "site", "download", siteId, Path.GetFullPath(zipFile));

        public static Result Deploy(string server, string moduleId, string folder)
            => Run(server, "deploy", moduleId, Path.GetFullPath(folder));

        public static Result Status(string server) => Run(server, "status");
    }
}
