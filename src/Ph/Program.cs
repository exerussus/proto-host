using System.Text;
using Ph;

Console.OutputEncoding = Encoding.UTF8;
try
{
    return await Commands.RunAsync(args);
}
catch (PhException e)
{
    Console.Error.WriteLine("ошибка: " + e.Message);
    return 1;
}
catch (HttpRequestException e)
{
    Console.Error.WriteLine("сервер недоступен: " + e.Message);
    return 1;
}
catch (TaskCanceledException)
{
    Console.Error.WriteLine("сервер не ответил вовремя");
    return 1;
}
