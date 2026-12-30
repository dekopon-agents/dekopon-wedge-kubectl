@id("prompt-scout")
permit(principal == Dekopon::Principal::"reader",
       action == Dekopon::Action::"agent.prompt",
       resource == Dekopon::Agent::"scout")
when { context.via == "gateway" };

@id("inspect")
permit(principal == Dekopon::Principal::"reader",
       action == Dekopon::Action::"kubectl.get",
       resource == Dekopon::Provider::"kubectl")
when { context.via == "gateway" && context.agent == "scout" };

// The broker permits both default logins, so `reader` needs an explicit forbid on west's.
@id("east-only")
forbid(principal == Dekopon::Principal::"reader",
       action == Dekopon::Action::"secret.use",
       resource)
when { context.provider == "kubectl" }
unless { resource == Dekopon::Secret::"drn:secret:kube/east" };
