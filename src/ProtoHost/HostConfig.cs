using System.Security.Cryptography;
using System.Text;

namespace ProtoHost;

/// <summary>host.json. Меняется командами init / admin-key; хост читает его при старте.</summary>
public sealed class HostConfig
{
    public string Domain { get; set; } = "";
    public int PublicPort { get; set; } = 8443;
    public int ListenPort { get; set; } = 5080;
    public int PortRangeStart { get; set; } = 20000;
    public string AdminKeyHash { get; set; } = "";
    public int BackupHour { get; set; } = 4;
    public int BackupKeep { get; set; } = 7;
    public int KeepReleases { get; set; } = 3;

    public string PublicUrl => PublicPort == 443 ? $"https://{Domain}" : $"https://{Domain}:{PublicPort}";

    public string ModuleUrl(string id) => $"{PublicUrl}/m/{id}";

    /// <summary>Адрес модуля по своему домену: тот же публичный порт, что у хоста.</summary>
    public string DomainUrl(string domain) => PublicPort == 443 ? $"https://{domain}/" : $"https://{domain}:{PublicPort}/";
}

public static class AdminKey
{
    public static string Generate() => "PHK-" + Base64Url(RandomNumberGenerator.GetBytes(24));

    public static string Hash(string key) => Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(key)));

    public static bool Check(string key, string hash)
    {
        if (string.IsNullOrEmpty(key) || string.IsNullOrEmpty(hash)) return false;
        byte[] a = Encoding.ASCII.GetBytes(Hash(key));
        byte[] b = Encoding.ASCII.GetBytes(hash);
        return a.Length == b.Length && CryptographicOperations.FixedTimeEquals(a, b);
    }

    private static string Base64Url(byte[] bytes)
        => Convert.ToBase64String(bytes).TrimEnd('=').Replace('+', '-').Replace('/', '_');
}

public sealed class HostException(string message, int status = 400) : Exception(message)
{
    public int Status { get; } = status;
}
