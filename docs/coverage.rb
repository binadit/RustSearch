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
register = routes.sort.map do |method, path, operation, version|
  key = "#{method} #{path}"
  evidence = compared.include?(key) ? 'benchmarks/catalog.mjs' : nil
  evidence = 'benchmarks/write.mjs' if writes.include?(key)
  evidence = 'benchmarks/dynamic.mjs' if dynamic.include?(key)
  evidence = 'benchmarks/client.cjs' if client.include?(key)
  { route: key, operation: operation, added: version,
    status: evidence ? 'partial' : 'unverified', evidence: evidence }
end
missing = (compared + writes + dynamic + client) - register.map { |row| row.fetch(:route) }
abort "Reference routes changed: #{missing.join(', ')}" unless missing.empty?
puts JSON.pretty_generate(register)
