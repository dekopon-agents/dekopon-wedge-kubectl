// A preview and a change are the same capability, method and path. The query tells them apart, so it's
// compared whole and in order: anything looser can let `force` or a second `dryRun` through.
@id("kubectl-preview")
permit(principal == Dekopon::Principal::"operator",
       action == Dekopon::Action::"kubectl.change", resource == Dekopon::Provider::"kubectl");
@id("kubectl-preview-requests")
forbid(principal, action == Dekopon::Action::"kubectl.change", resource)
when { context has request }
unless {
  context.request.url.host == "kubernetes.example.test" && (
    (context.request.method == "GET" &&
      ["/api", "/apis", "/apis/apps/v1/namespaces/a/deployments/api"].contains(context.request.url.path)) ||
    (context.request.method == "PATCH" &&
      context.request.url.path == "/apis/apps/v1/namespaces/a/deployments/api" &&
      context.request.url has query &&
      context.request.url.query == "dryRun=All&fieldManager=dekopon" &&
      context.request has headers && context.request.headers has "content-type" &&
      context.request.headers["content-type"] == "application/apply-patch+yaml")
  )
};
