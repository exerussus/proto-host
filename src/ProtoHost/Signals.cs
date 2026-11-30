using System.Runtime.InteropServices;

namespace ProtoHost;

/// <summary>Мягкая остановка процесса (SIGTERM) — Process.Kill на Linux шлёт только SIGKILL.</summary>
internal static class Signals
{
    private const int SigTerm = 15;

    [DllImport("libc", EntryPoint = "kill", SetLastError = true)]
    private static extern int Kill(int pid, int signal);

    public static bool Terminate(int pid)
    {
        if (!OperatingSystem.IsLinux() && !OperatingSystem.IsMacOS()) return false;
        try { return Kill(pid, SigTerm) == 0; }
        catch (DllNotFoundException) { return false; }
        catch (EntryPointNotFoundException) { return false; }
    }
}
