namespace ProtoHost.Contracts;

public static class ModuleStates
{
    public const string Off = "off";
    public const string Starting = "starting";
    public const string Running = "running";
    public const string Restarting = "restarting";
    public const string Crashed = "crashed";
    public const string NoRelease = "no-release";
}

public sealed class ModuleStatus
{
    public string Id { get; set; } = "";
    public string Name { get; set; } = "";
    public bool Enabled { get; set; }
    public string State { get; set; } = ModuleStates.Off;
    public int Release { get; set; }
    public int[] Releases { get; set; } = [];
    public int? Pid { get; set; }
    public int MemoryMb { get; set; }
    public int MemoryLimitMb { get; set; }
    public int Restarts { get; set; }
    public string? LastError { get; set; }
    public DateTimeOffset? StartedAt { get; set; }
    public string Url { get; set; } = "";
    /// <summary>Свои домены модуля (ph domain) и адреса по ним.</summary>
    public string[] Domains { get; set; } = [];
    public string[] DomainUrls { get; set; } = [];
}

public sealed class HostStatus
{
    public string Version { get; set; } = "";
    public string Url { get; set; } = "";
    public long UptimeSeconds { get; set; }
    public long DiskFreeMb { get; set; }
    public List<ModuleStatus> Modules { get; set; } = [];
}

public sealed class ErrorResponse
{
    public string Error { get; set; } = "";
}
