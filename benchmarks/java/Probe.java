import java.util.UUID;
import org.apache.hc.core5.http.HttpHost;
import org.opensearch.client.opensearch.OpenSearchClient;
import org.opensearch.client.opensearch._types.Refresh;
import org.opensearch.client.transport.httpclient5.ApacheHttpClient5TransportBuilder;
import org.opensearch.client.transport.httpclient5.ResponseException;

public final class Probe {
    public record Ticket(String subject, int minutes) {}

    private static void check(boolean passed, String stage) {
        if (!passed) throw new AssertionError(stage);
    }

    private static void run(int port) throws Exception {
        var host = new HttpHost("http", "127.0.0.1", port);
        try (var transport = ApacheHttpClient5TransportBuilder.builder(host).build()) {
            var client = new OpenSearchClient(transport);
            var index = "java-" + UUID.randomUUID();
            check(!client.indices().exists(i -> i.index(index)).value(), "index already exists");
            var created = client.indices().create(i -> i.index(index).mappings(m -> m
                .properties("subject", p -> p.text(t -> t))
                .properties("minutes", p -> p.long_(n -> n))));
            try {
                check(created.acknowledged() && created.shardsAcknowledged(), "index acknowledgement");
                check(!client.get(g -> g.index(index).id("absent"), Ticket.class).found(), "missing ID");
                var original = new Ticket("Printer offline", 15);
                var other = new Ticket("Scanner offline", 30);
                client.create(c -> c.index(index).id("a").document(original).refresh(Refresh.True));
                try {
                    client.create(c -> c.index(index).id("a").document(other));
                    throw new AssertionError("Expected duplicate ID conflict");
                } catch (ResponseException error) {
                    check(error.status() == 409, "conflict status");
                }
                check(original.equals(client.get(g -> g.index(index).id("a"), Ticket.class).source()),
                      "duplicate changed original");
                client.index(i -> i.index(index).id("b").document(other).refresh(Refresh.True));
                check(client.count(c -> c.index(index)).count() == 2, "document count");
                var result = client.search(s -> s.index(index).query(q -> q.matchPhrase(m ->
                    m.field("subject").query("printer offline"))), Ticket.class);
                var hits = result.hits().hits();
                check(hits.size() == 1 && "a".equals(hits.getFirst().id())
                    && original.equals(hits.getFirst().source()), "phrase result");
                client.delete(d -> d.index(index).id("a").refresh(Refresh.True));
                check(!client.exists(e -> e.index(index).id("a")).value(), "deleted ID");
            } finally {
                client.indices().delete(d -> d.index(index));
            }
            check(!client.indices().exists(i -> i.index(index)).value(), "index cleanup");
            System.out.println("Java client passed on loopback port " + port);
        }
    }

    public static void main(String[] args) throws Exception {
        for (String arg : args) run(Integer.parseInt(arg));
    }
}
