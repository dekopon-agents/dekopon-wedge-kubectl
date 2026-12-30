@id("kubectl-delete")
permit(principal == Dekopon::Principal::"operator",
       action == Dekopon::Action::"kubectl.delete", resource == Dekopon::Provider::"kubectl");
@id("kubectl-delete-requests")
forbid(principal, action == Dekopon::Action::"kubectl.delete", resource)
when { context has request }
unless {
  context.request.url.host == "kubernetes.example.test" && (
    (context.request.method == "GET" &&
      ["/api", "/apis", "/apis/apps/v1/namespaces/a/deployments"].contains(context.request.url.path)) ||
    (context.request.method == "DELETE" &&
      ["/apis/apps/v1/namespaces/a/deployments/api",
       "/apis/apps/v1/namespaces/a/deployments/worker"].contains(context.request.url.path))
  )
};
