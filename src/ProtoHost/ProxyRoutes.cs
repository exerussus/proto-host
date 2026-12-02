using Yarp.ReverseProxy.Configuration;

namespace ProtoHost;

/// <summary>
/// Маршруты включённых модулей → 127.0.0.1:&lt;порт модуля&gt;: /m/&lt;id&gt;/… (префикс срезается) и свои домены модуля —
/// весь запрос на домен как есть. Маршрут домена раньше остальных (Order −1): на чужом домене не видны ни /admin, ни /m/.
/// </summary>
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
            if (m.State.Domains.Count > 0)
                routes.Add(new RouteConfig
                {
                    RouteId = "domain-" + m.Id,
                    ClusterId = "cluster-" + m.Id,
                    Order = -1,
                    Match = new RouteMatch { Hosts = m.State.Domains.ToArray(), Path = "/{**rest}" },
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
