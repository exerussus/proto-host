using Yarp.ReverseProxy.Configuration;

namespace ProtoHost;

/// <summary>Маршруты /m/&lt;id&gt;/… → 127.0.0.1:&lt;порт модуля&gt; для включённых модулей (префикс срезается).</summary>
public sealed class ProxyRoutes(InMemoryConfigProvider provider)
{
    public void Update(IEnumerable<ModuleRunner> modules)
    {
        var routes = new List<RouteConfig>();
        var clusters = new List<ClusterConfig>();
        foreach (ModuleRunner m in modules)
        {
            if (!m.State.Enabled || m.State.Port == 0 || m.State.Current == 0) continue;
            string prefix = "/m/" + m.Id;
            routes.Add(new RouteConfig
            {
                RouteId = "route-" + m.Id,
                ClusterId = "cluster-" + m.Id,
                Match = new RouteMatch { Path = prefix + "/{**rest}" },
                Transforms = new[] { new Dictionary<string, string> { ["PathRemovePrefix"] = prefix } },
            });
            clusters.Add(new ClusterConfig
            {
                ClusterId = "cluster-" + m.Id,
                Destinations = new Dictionary<string, DestinationConfig>
                {
                    ["local"] = new DestinationConfig { Address = $"http://127.0.0.1:{m.State.Port}" },
                },
            });
        }
        provider.Update(routes, clusters);
    }
}
