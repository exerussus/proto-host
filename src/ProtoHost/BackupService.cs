namespace ProtoHost;

/// <summary>Раз в сутки в BackupHour (время сервера) — бэкап данных всех модулей.</summary>
public sealed class BackupService(Supervisor supervisor, HostConfig config, HostPaths paths, ILogger<BackupService> log) : BackgroundService
{
    protected override async Task ExecuteAsync(CancellationToken stoppingToken)
    {
        string mark = Path.Combine(paths.Root, "backups", ".last");
        while (!stoppingToken.IsCancellationRequested)
        {
            try
            {
                string today = DateTime.Now.ToString("yyyyMMdd");
                string last = File.Exists(mark) ? File.ReadAllText(mark).Trim() : "";
                if (DateTime.Now.Hour >= config.BackupHour && last != today)
                {
                    supervisor.NightlyBackup();
                    Directory.CreateDirectory(Path.GetDirectoryName(mark)!);
                    File.WriteAllText(mark, today);
                    log.LogInformation("ночной бэкап готов");
                }
            }
            catch (Exception e)
            {
                log.LogWarning("ночной бэкап: {Error}", e.Message);
            }

            try { await Task.Delay(TimeSpan.FromMinutes(10), stoppingToken); }
            catch (OperationCanceledException) { }
        }
    }
}
