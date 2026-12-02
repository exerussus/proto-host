using ProtoHost.Module;

// Готовый модуль «таблицы»: именованные таблицы для конфигов и контента (см. ProtoTables).
// Универсальный — id задаёт выкатка: ph deploy <id> modules\Tables\out; запись — ph secret <id> EDITOR_TOKEN=…
var builder = ProtoModule.CreateBuilder(args);
var app = builder.Build();
app.UseProto();
app.MapProtoTables();
app.MapGet("/", (ModuleContext module, TableStore tables) => $"{module.Id}: таблиц {tables.Names().Count}");
app.Run();
