import java.util.UUID;
import org.apache.hc.core5.http.HttpHost;
import org.opensearch.client.opensearch.OpenSearchClient;
import org.opensearch.client.opensearch._types.Refresh;
import org.opensearch.client.transport.httpclient5.ApacheHttpClient5TransportBuilder;
import org.opensearch.client.transport.httpclient5.ResponseException;

public final class Probe {
    public record Ticket(String subject, int minutes, String team, String owner) {}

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
                .properties("team", p -> p.keyword(k -> k))
                .properties("owner", p -> p.keyword(k -> k))
                .properties("minutes", p -> p.long_(n -> n))));
            try {
                check(created.acknowledged() && created.shardsAcknowledged(), "index acknowledgement");
                check(!client.get(g -> g.index(index).id("absent"), Ticket.class).found(), "missing ID");
                var original = new Ticket("Printer offline", 15, "West", "A");
                var other = new Ticket("Scanner offline", 30, "West", "A");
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
                var metrics = client.search(s -> s.index(index).size(0)
                    .aggregations("times", a -> a.stats(m -> m.field("minutes")))
                    .aggregations("samples", a -> a.valueCount(m -> m.field("minutes")))
                    .aggregations("average", a -> a.avg(m -> m.field("minutes")))
                    .aggregations("fast", a -> a.min(m -> m.field("minutes")))
                    .aggregations("slow", a -> a.max(m -> m.field("minutes")))
                    .aggregations("total", a -> a.sum(m -> m.field("minutes")))
                    .aggregations("teams", a -> a.terms(t -> t.field("team"))
                        .aggregations("owners", child -> child.cardinality(c -> c.field("owner")))),
                    Ticket.class).aggregations();
                var stats = metrics.get("times").stats();
                check(stats.count() == 2 && stats.sum() == 45, "stats");
                check(metrics.get("samples").valueCount().value() == 2, "value_count");
                check(metrics.get("average").avg().value() == 22.5, "avg");
                check(metrics.get("fast").min().value() == 15, "min");
                check(metrics.get("slow").max().value() == 30, "max");
                check(metrics.get("total").sum().value() == 45, "sum");
                var teams = metrics.get("teams").sterms().buckets().array();
                check(teams.size() == 1 && "West".equals(teams.getFirst().key())
                    && teams.getFirst().docCount() == 2, "keyword terms");
                check(teams.getFirst().aggregations().get("owners").cardinality().value() == 1,
                    "distinct owners");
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
