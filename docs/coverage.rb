# Usage: ruby docs/coverage.rb /path/to/checked-out-opensearch-api-specification
# Offline consistency check: ruby docs/coverage.rb --check
require 'digest'
require 'json'

HEADER = %w[route operation added status evidence].join("\t")
# Upstream 1687111, sorted method/path, operation ID and added version only.
BASELINE = '8ebbc66000ae21c8aebeb98c32d4f9480f9ee0e076324def5dca6c08c3ef8837'

def local_routes(tsv)
  lines = tsv.lines.map(&:chomp)
  abort 'Invalid routes.tsv header' unless lines.shift == HEADER
  metadata = lines.map { |line| line.split("\t", -1).first(3) }
  digest = Digest::SHA256.new
  metadata.each { |row| digest << row.join("\t") << "\n" }
  abort 'Unexpected reference digest in routes.tsv' unless digest.hexdigest == BASELINE
  metadata.map { |key, operation, version| [*key.split(' ', 2), operation, version] }
end

def check_contract(register)
  partial = register.select { |row| row.fetch(:status) == 'partial' }
  partial.map { |row| row.fetch(:evidence) }.uniq.each do |probe|
    path = File.join(__dir__, '..', probe)
    abort "Missing probe: #{probe}" unless File.file?(path) && File.size?(path)
  end

  # Specific supported shapes in the local contract, not wildcard parity.
  expected = partial.map do |row|
    row.fetch(:route).sub('/_nodes/{node_id_or_metric}', '/_nodes/_local')
       .sub('/_stats/{metric}', '/_stats/docs')
       .sub('/pipeline/{id}', '/pipeline/{name}')
  end
  expected.concat([
    'GET /healthz', 'GET /_rustsearch/admission', 'HEAD /_rustsearch/admission',
    'GET /_rustsearch/replication', 'POST /_rustsearch/cluster/members',
    'POST /_rustsearch/streams/{name}/retention'
  ])
  # Built and locally tested, but never compared with a reference
  # installation. These reference routes stay unverified in the register.
  uncompared = [
    'GET /_cat/allocation',
    'GET /_cat/allocation/{node_id}',
    'GET /_cat/segment_replication',
    'GET /_cat/segment_replication/{index}',
    'GET /_cat/nodeattrs',
    'GET /_cat/fielddata',
    'GET /_cat/fielddata/{fields}',
    'GET /_remote/info',
    'GET /_cluster/stats/nodes/{node_id}',
    'GET /_cluster/stats/{metric}/nodes/{node_id}',
    'GET /_cluster/stats/{metric}/{index_metric}/nodes/{node_id}',
    'PUT /_settings',
    'GET /_tasks',
    'GET /_tasks/{task_id}',
    'POST /_tasks/_cancel',
    'POST /_tasks/{task_id}/_cancel',
    'GET /_cat/tasks',
    'GET /_recovery',
    'GET /{index}/_recovery',
    'GET /_cat/recovery',
    'GET /_cat/recovery/{index}',
    'GET /_shard_stores',
    'GET /{index}/_shard_stores',
    'GET /_nodes/stats/{metric}',
    'GET /_nodes/stats/{metric}/{index_metric}',
    'GET /_nodes/{node_id}/stats',
    'GET /_nodes/{node_id}/stats/{metric}',
    'GET /_nodes/{node_id}/stats/{metric}/{index_metric}',
    'GET /_snapshot/_status',
    'GET /_snapshot/{repository}/_status',
    'GET /_snapshot/{repository}/{snapshot}/{index}/_status',
    'GET /_cat/repositories',
    'GET /_cat/snapshots/{repository}',
    'GET /_search/scroll/{scroll_id}',
    'POST /_search/scroll/{scroll_id}',
    'DELETE /_search/scroll/{scroll_id}',
  ]
  uncompared.each do |route|
    row = register.find { |entry| entry.fetch(:route) == route }
    abort "Uncompared route is not unverified: #{route}" unless row && row.fetch(:status) == 'unverified'
  end
  expected.concat(uncompared)
  paths = JSON.parse(File.read(File.join(__dir__, 'openapi.json'))).fetch('paths')
  actual = paths.flat_map do |path, item|
    (item.keys & %w[get head post put patch delete options trace]).map { |m| "#{m.upcase} #{path}" }
  end
  abort 'Ambiguous local route translation' unless expected.uniq.size == expected.size
  missing = expected - actual
  extra = actual - expected
  abort "Missing OpenAPI operations: #{missing.join(', ')}" unless missing.empty?
  abort "Untracked OpenAPI operations: #{extra.join(', ')}" unless extra.empty?
  plan = File.read(File.join(__dir__, 'plan.md'))
  counts = "On main, #{partial.size} pairs have partial comparison evidence and #{register.size - partial.size} are unverified."
  unless plan.include?("covers #{register.size} method/path pairs") && plan.include?(counts)
    abort 'Review route counts in docs/plan.md'
  end
  puts "Verified #{register.size} reference routes, #{partial.size} partial, #{actual.size} OpenAPI operations"
end

if ARGV == ['--check']
  tsv = File.read(File.join(__dir__, 'routes.tsv'))
  routes = local_routes(tsv)
else
  require 'yaml'
  root = ARGV.fetch(0)
  files = Dir.glob(File.join(root, 'spec/namespaces/*.yaml')).sort
  abort 'No API specifications found' if files.empty?
  routes = []
  files.each do |file|
    YAML.safe_load_file(file, aliases: true).fetch('paths').each do |path, methods|
      methods.each do |method, operation|
        next unless %w[get head post put patch delete options].include?(method)
        routes << [method.upcase, path, operation.fetch('operationId'), operation['x-version-added']]
      end
    end
  end
  abort 'Empty specification' if routes.empty?
end

# The comparison checks these request shapes only, never complete route parity.
compared = [
  'PUT /{index}', 'DELETE /{index}', 'POST /{index}/_bulk',
  'POST /{index}/_search', 'POST /{index}/_count'
]
writes = ['GET /{index}/_doc/{id}', 'DELETE /{index}/_doc/{id}']
dynamic = ['PUT /{index}/_doc/{id}', 'POST /{index}/_mget', 'GET /{index}/_source/{id}']
client = ['GET /{index}/_count', 'HEAD /{index}', 'PUT /{index}/_bulk', 'POST /{index}/_update/{id}']
components = ['GET /_component_template','POST /_index_template/_simulate_index/{name}','POST /_index_template/_simulate','POST /_index_template/_simulate/{name}'] + %w[GET HEAD PUT POST DELETE].map { |method| "#{method} /_component_template/{name}" }
refresh = ['GET /_refresh','POST /_refresh']
cat_indices = ['GET /_cat/indices/{index}']
global_count = ['GET /_count','POST /_count']
field_mapping = ['GET /{index}/_mapping/field/{fields}','GET /_mapping/field/{fields}']
global_mapping = ['GET /_mapping','GET /_mappings','GET /{index}/_mappings']
segments = ['GET /_segments','GET /{index}/_segments']
flush = ['GET /_flush','POST /_flush','GET /{index}/_flush','POST /{index}/_flush']
cat_aliases = ['GET /_cat/aliases','GET /_cat/aliases/{name}']
cat_count = ['GET /_cat/count','GET /_cat/count/{index}']
term_vectors = %w[GET POST].flat_map { |verb| ["#{verb} /{index}/_termvectors", "#{verb} /{index}/_termvectors/{id}", "#{verb} /{index}/_mtermvectors", "#{verb} /_mtermvectors"] }
rank_eval = ['GET /{index}/_rank_eval', 'POST /{index}/_rank_eval']
server_tables = ['GET /_cat/nodes', 'GET /_cat/cluster_manager', 'GET /_cat/master', 'GET /_cat/plugins', 'GET /_cat/pending_tasks', 'GET /_cluster/pending_tasks', 'GET /_cluster/settings']
cat_shards = ['GET /_cat/health', 'GET /_cat/shards', 'GET /_cat/shards/{index}', 'GET /_cat/segments', 'GET /_cat/segments/{index}', 'GET /_cluster/health/{index}']
older_templates = ['GET /_template'] + %w[GET HEAD PUT POST DELETE].map { |method| "#{method} /_template/{name}" }
snapshots = ['GET /_snapshot', 'POST /_snapshot/{repository}/_verify', 'POST /_snapshot/{repository}/_cleanup', 'GET /_snapshot/{repository}/{snapshot}/_status', 'POST /_snapshot/{repository}/{snapshot}/_restore', 'PUT /_snapshot/{repository}/{snapshot}/_clone/{target_snapshot}'] + %w[GET PUT POST DELETE].flat_map { |method| ["#{method} /_snapshot/{repository}", "#{method} /_snapshot/{repository}/{snapshot}"] }
inventory = ['GET /_stats', 'GET /_nodes/stats', 'GET /_cluster/stats', 'GET /{index}/_stats', 'POST /_cache/clear', 'POST /{index}/_cache/clear', 'GET /_search_shards', 'POST /_search_shards', 'GET /{index}/_search_shards', 'POST /{index}/_search_shards']
stats = ['GET /_stats/{metric}', 'GET /{index}/_stats/{metric}']
streams = ['DELETE /_data_stream/{name}','GET /_data_stream/_stats','GET /_data_stream/{name}/_stats','GET /_data_stream','GET /_data_stream/{name}','PUT /_data_stream/{name}']
rollover = ['POST /{alias}/_rollover','POST /{alias}/_rollover/{new_index}']
scroll = ['GET /_search/scroll','POST /_search/scroll','DELETE /_search/scroll']
pit = ['POST /{index}/_search/point_in_time','GET /_search','POST /_search','DELETE /_search/point_in_time','GET /_search/point_in_time/_all','DELETE /_search/point_in_time/_all']
templates = ['GET /_index_template', 'GET /_cat/templates', 'GET /_cat/templates/{name}'] + %w[GET HEAD PUT POST DELETE].map { |method| "#{method} /_index_template/{name}" }
direct = %w[PUT POST DELETE].product(%w[_alias _aliases]).map { |method, route| "#{method} /{index}/#{route}/{name}" }
direct += ['PUT /_alias', 'PUT /{index}/_alias', 'PUT /{index}/_aliases'] + %w[PUT POST].product(%w[_alias _aliases]).map { |method, route| "#{method} /#{route}/{name}" }
aliases = ['GET /_alias','GET /_aliases','GET /{index}/_alias','HEAD /{index}/_alias','GET /{index}/_alias/{name}','HEAD /{index}/_alias/{name}','POST /_aliases','HEAD /_alias/{name}','GET /_alias/{name}']
copies = ['POST /_reindex']
closing = ['POST /{index}/_close', 'POST /{index}/_open']
blocks = ['PUT /{index}/_block/{block}', 'PUT /{index}/_settings', 'PUT /{index}/_clone/{target}', 'POST /{index}/_clone/{target}']
explanations = ['GET /{index}/_explain/{id}','POST /{index}/_explain/{id}']
analysis = ['GET /_analyze','POST /_analyze','GET /{index}/_analyze','POST /{index}/_analyze']
ingest = ['GET /_ingest/pipeline', 'GET /_ingest/pipeline/{id}', 'PUT /_ingest/pipeline/{id}',
          'DELETE /_ingest/pipeline/{id}', 'GET /_ingest/pipeline/_simulate', 'POST /_ingest/pipeline/_simulate',
          'GET /_ingest/pipeline/{id}/_simulate', 'POST /_ingest/pipeline/{id}/_simulate']
search_templates = %w[GET POST].flat_map { |verb| ["#{verb} /_render/template", "#{verb} /_render/template/{id}", "#{verb} /{index}/_search/template", "#{verb} /_msearch/template", "#{verb} /{index}/_msearch/template"] } + %w[GET PUT POST DELETE].map { |verb| "#{verb} /_scripts/{id}" }
search_pipelines = ['GET /_search/pipeline', 'GET /_search/pipeline/{id}', 'PUT /_search/pipeline/{id}', 'DELETE /_search/pipeline/{id}']
global_bulk = ['PUT /_bulk', 'POST /_bulk']
global_get = ['GET /_mget', 'POST /_mget']
global_multi = ['GET /_msearch','POST /_msearch']
multi = ['GET /{index}/_msearch', 'POST /{index}/_msearch']
reference = ['POST /{index}/_delete_by_query', 'POST /{index}/_doc/{id}', 'GET /{index}/_settings', 'GET /_settings', 'GET /_settings/{name}', 'GET /{index}/_settings/{name}', 'GET /{index}/_setting/{name}', 'PUT /{index}/_mapping', 'POST /{index}/_mapping', 'POST /{index}/_update_by_query']
field_caps = ['GET /_field_caps', 'POST /_field_caps', 'GET /{index}/_field_caps', 'POST /{index}/_field_caps', 'PUT /{index}/_mappings', 'POST /{index}/_mappings']
validation = ['GET /_validate/query', 'POST /_validate/query', 'GET /{index}/_validate/query', 'POST /{index}/_validate/query']
parity = [
  'HEAD /', 'HEAD /{index}/_source/{id}', 'GET /{index}/_refresh', 'POST /{index}/_refresh',
  'GET /', 'GET /_cluster/health', 'GET /_nodes', 'GET /_nodes/{node_id_or_metric}', 'GET /_cat/indices', 'GET /{index}',
  'GET /{index}/_mapping', 'HEAD /{index}/_doc/{id}', 'PUT /{index}/_create/{id}',
  'POST /{index}/_create/{id}', 'POST /{index}/_doc', 'GET /{index}/_mget', 'GET /{index}/_search'
]
register = routes.sort.map do |method, path, operation, version|
  key = "#{method} #{path}"
  evidence = compared.include?(key) ? 'benchmarks/catalog.mjs' : nil
  evidence = 'benchmarks/write.mjs' if writes.include?(key)
  evidence = 'benchmarks/dynamic.mjs' if dynamic.include?(key)
  evidence = 'benchmarks/client.cjs' if client.include?(key)
  evidence = 'benchmarks/components.mjs' if components.include?(key)
  evidence = 'benchmarks/refresh.mjs' if refresh.include?(key)
  evidence = 'benchmarks/cat-indices.mjs' if cat_indices.include?(key)
  evidence = 'benchmarks/global-count.mjs' if global_count.include?(key)
  evidence = 'benchmarks/field-mapping.mjs' if field_mapping.include?(key)
  evidence = 'benchmarks/global-mapping.mjs' if global_mapping.include?(key)
  evidence = 'benchmarks/segments.mjs' if segments.include?(key)
  evidence = 'benchmarks/flush.mjs' if flush.include?(key)
  evidence = 'benchmarks/cat-aliases.mjs' if cat_aliases.include?(key)
  evidence = 'benchmarks/cat-count.mjs' if cat_count.include?(key)
  evidence = 'benchmarks/stats.mjs' if stats.include?(key)
  evidence = 'benchmarks/streams.mjs' if streams.include?(key)
  evidence = 'benchmarks/rollover.mjs' if rollover.include?(key)
  evidence = 'benchmarks/scroll.mjs' if scroll.include?(key)
  evidence = 'benchmarks/pit.mjs' if pit.include?(key)
  evidence = 'benchmarks/templates.mjs' if templates.include?(key)
  evidence = 'benchmarks/write-alias.mjs' if direct.include?(key)
  evidence = 'benchmarks/aliases.mjs' if aliases.include?(key)
  evidence = 'benchmarks/reindex.mjs' if copies.include?(key)
  evidence = 'benchmarks/closed.mjs' if closing.include?(key)
  evidence = 'benchmarks/block.mjs' if blocks.include?(key)
  evidence = 'benchmarks/explain.mjs' if explanations.include?(key)
  evidence = 'benchmarks/analyze.mjs' if analysis.include?(key)
  evidence = 'benchmarks/global-msearch.mjs' if global_multi.include?(key)
  evidence = 'benchmarks/global-mget.mjs' if global_get.include?(key)
  evidence = 'benchmarks/global-bulk.mjs' if global_bulk.include?(key)
  evidence = 'benchmarks/ingest.mjs' if ingest.include?(key)
  evidence = 'benchmarks/search-pipeline.mjs' if search_pipelines.include?(key)
  evidence = 'benchmarks/search-template.mjs' if search_templates.include?(key)
  evidence = 'benchmarks/msearch.mjs' if multi.include?(key)
  evidence = 'benchmarks/parity.mjs' if parity.include?(key)
  evidence = 'benchmarks/document-reference.mjs' if reference.include?(key)
  evidence = 'benchmarks/field-caps.mjs' if field_caps.include?(key)
  evidence = 'benchmarks/validate-query.mjs' if validation.include?(key)
  evidence = 'benchmarks/resolve-index.mjs' if key == 'GET /_resolve/index/{name}'
  evidence = 'benchmarks/forcemerge.mjs' if ['POST /_forcemerge', 'POST /{index}/_forcemerge'].include?(key)
  evidence = 'benchmarks/term-vectors.mjs' if term_vectors.include?(key)
  evidence = 'benchmarks/rank-eval.mjs' if rank_eval.include?(key)
  evidence = 'benchmarks/server-tables.mjs' if server_tables.include?(key)
  evidence = 'benchmarks/older-templates.mjs' if older_templates.include?(key)
  evidence = 'benchmarks/snapshots.mjs' if snapshots.include?(key)
  evidence = 'benchmarks/inventory.mjs' if inventory.include?(key)
  evidence = 'benchmarks/cat-shards.mjs' if cat_shards.include?(key)
  { route: key, operation: operation, added: version,
    status: evidence ? 'partial' : 'unverified', evidence: evidence }
end
missing = (reference + term_vectors + rank_eval + cat_shards + server_tables + inventory + snapshots + older_templates + field_caps + validation + compared + writes + dynamic + client + multi + global_multi + global_get + global_bulk + ingest + search_pipelines + search_templates + parity + copies + blocks + closing + analysis + aliases + explanations + templates + components + refresh + cat_indices + global_count + global_mapping + field_mapping + segments + flush + cat_aliases + cat_count + stats + scroll + pit + rollover + direct + streams) - register.map { |row| row.fetch(:route) }
abort "Reference routes changed: #{missing.join(', ')}" unless missing.empty?
if tsv || ARGV[1] == '--tsv'
  output = HEADER + "\n"
  register.each { |row| output << row.values.map { |value| value || '-' }.join("\t") << "\n" }
  if tsv
    abort 'Stale routes.tsv evidence. Regenerate from the pinned upstream specification.' unless output == tsv
    check_contract(register)
  else
    print output
  end
else
  puts JSON.pretty_generate(register)
end
