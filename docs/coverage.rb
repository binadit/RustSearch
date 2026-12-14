# Usage: ruby docs/coverage.rb /path/to/checked-out-opensearch-api-specification
require 'yaml'
require 'json'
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
# The comparison checks these request shapes only, never complete route parity.
compared = [
  'PUT /{index}', 'DELETE /{index}', 'POST /{index}/_bulk',
  'POST /{index}/_search', 'POST /{index}/_count'
]
writes = ['GET /{index}/_doc/{id}', 'DELETE /{index}/_doc/{id}']
dynamic = ['PUT /{index}/_doc/{id}', 'POST /{index}/_mget', 'GET /{index}/_source/{id}']
client = ['GET /{index}/_count', 'HEAD /{index}', 'PUT /{index}/_bulk', 'POST /{index}/_update/{id}']
components = ['GET /_component_template','POST /_index_template/_simulate_index/{name}'] + %w[GET HEAD PUT POST DELETE].map { |method| "#{method} /_component_template/{name}" }
refresh = ['GET /_refresh','POST /_refresh']
cat_indices = ['GET /_cat/indices/{index}']
global_count = ['GET /_count','POST /_count']
field_mapping = ['GET /{index}/_mapping/field/{fields}']
global_mapping = ['GET /_mapping','GET /_mappings','GET /{index}/_mappings']
segments = ['GET /_segments','GET /{index}/_segments']
flush = ['GET /_flush','POST /_flush','GET /{index}/_flush','POST /{index}/_flush']
cat_aliases = ['GET /_cat/aliases','GET /_cat/aliases/{name}']
cat_count = ['GET /_cat/count','GET /_cat/count/{index}']
stats = ['GET /_stats/{metric}', 'GET /{index}/_stats/{metric}']
streams = ['DELETE /_data_stream/{name}','GET /_data_stream/_stats','GET /_data_stream/{name}/_stats','GET /_data_stream','GET /_data_stream/{name}','PUT /_data_stream/{name}']
rollover = ['POST /{alias}/_rollover','POST /{alias}/_rollover/{new_index}']
scroll = ['GET /_search/scroll','POST /_search/scroll','DELETE /_search/scroll']
pit = ['POST /{index}/_search/point_in_time','GET /_search','POST /_search','DELETE /_search/point_in_time']
templates = ['GET /_index_template'] + %w[GET HEAD PUT POST DELETE].map { |method| "#{method} /_index_template/{name}" }
direct = %w[PUT POST DELETE].product(%w[_alias _aliases]).map { |method, route| "#{method} /{index}/#{route}/{name}" }
aliases = ['GET /_alias','GET /_aliases','GET /{index}/_alias','HEAD /{index}/_alias','GET /{index}/_alias/{name}','HEAD /{index}/_alias/{name}','POST /_aliases','HEAD /_alias/{name}','GET /_alias/{name}']
copies = ['POST /_reindex']
explanations = ['GET /{index}/_explain/{id}','POST /{index}/_explain/{id}']
analysis = ['GET /_analyze','POST /_analyze','GET /{index}/_analyze','POST /{index}/_analyze']
ingest = ['GET /_ingest/pipeline', 'GET /_ingest/pipeline/{id}', 'PUT /_ingest/pipeline/{id}',
          'DELETE /_ingest/pipeline/{id}', 'GET /_ingest/pipeline/_simulate', 'POST /_ingest/pipeline/_simulate',
          'GET /_ingest/pipeline/{id}/_simulate', 'POST /_ingest/pipeline/{id}/_simulate']
search_pipelines = ['GET /_search/pipeline', 'GET /_search/pipeline/{id}', 'PUT /_search/pipeline/{id}', 'DELETE /_search/pipeline/{id}']
global_bulk = ['PUT /_bulk', 'POST /_bulk']
global_get = ['GET /_mget', 'POST /_mget']
global_multi = ['GET /_msearch','POST /_msearch']
multi = ['GET /{index}/_msearch', 'POST /{index}/_msearch']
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
  evidence = 'benchmarks/explain.mjs' if explanations.include?(key)
  evidence = 'benchmarks/analyze.mjs' if analysis.include?(key)
  evidence = 'benchmarks/global-msearch.mjs' if global_multi.include?(key)
  evidence = 'benchmarks/global-mget.mjs' if global_get.include?(key)
  evidence = 'benchmarks/global-bulk.mjs' if global_bulk.include?(key)
  evidence = 'benchmarks/ingest.mjs' if ingest.include?(key)
  evidence = 'benchmarks/search-pipeline.mjs' if search_pipelines.include?(key)
  evidence = 'benchmarks/msearch.mjs' if multi.include?(key)
  evidence = 'benchmarks/parity.mjs' if parity.include?(key)
  { route: key, operation: operation, added: version,
    status: evidence ? 'partial' : 'unverified', evidence: evidence }
end
missing = (compared + writes + dynamic + client + multi + global_multi + global_get + global_bulk + ingest + search_pipelines + parity + copies + analysis + aliases + explanations + templates + components + refresh + cat_indices + global_count + global_mapping + field_mapping + segments + flush + cat_aliases + cat_count + stats + scroll + pit + rollover + direct + streams) - register.map { |row| row.fetch(:route) }
abort "Reference routes changed: #{missing.join(', ')}" unless missing.empty?
if ARGV[1] == '--tsv'
  puts "route\toperation\tadded\tstatus\tevidence"
  register.each { |row| puts row.values.map { |value| value || '-' }.join("\t") }
else
  puts JSON.pretty_generate(register)
end
