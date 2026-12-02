namespace ProtoHost;

/// <summary>state.json модуля: включён ли, текущий выпуск, список выпусков, внутренний порт, свои домены.</summary>
public sealed class ModuleState
{
    public bool Enabled { get; set; }
    public int Current { get; set; }
    public List<int> Releases { get; set; } = [];
    public int Port { get; set; }
    public List<string> Domains { get; set; } = [];
}
