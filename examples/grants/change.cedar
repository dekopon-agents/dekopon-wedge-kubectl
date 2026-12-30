@id("kubectl-change")
permit(principal == Dekopon::Principal::"operator",
       action == Dekopon::Action::"kubectl.change", resource == Dekopon::Provider::"kubectl");
@id("kubectl-change-requests")
forbid(principal, action == Dekopon::Action::"kubectl.change", resource)
when { context has request }
unless {
  context.request.url.host == "kubernetes.example.test" && (
    (context.request.method == "GET" &&
      ["/api", "/apis", "/apis/apps/v1/namespaces/a/replicasets"].contains(context.request.url.path)) ||
    (["GET", "PATCH"].contains(context.request.method) &&
      ["/apis/apps/v1/namespaces/a/deployments/api",
       "/apis/apps/v1/namespaces/a/deployments/api/scale",
       "/apis/lab.test/v2/namespaces/a/lanterns/red"].contains(context.request.url.path))
  )
};
