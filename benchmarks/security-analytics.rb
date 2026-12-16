# Offline schema inventory only. Accept no event data or remote input.
require 'digest'
require 'yaml'

abort 'Usage: ruby benchmarks/security-analytics.rb SPEC_ROOT' unless ARGV.length == 1
pins = {
  'namespaces/security_analytics.yaml' => 'd23af926d9cc40944dc0e931663dbdcb41b29ed14c290899afd42be54600b5e9',
  'schemas/security_analytics.alerts.yaml' => '7ecb98b11795d2b681c6c7c9c51a2b10e7e7bc8da3b7bb63f8aaeff50a5e6514',
  'schemas/security_analytics.findings.yaml' => '1ea61ea445d2d2e159d7ec7f453d2e61eb3a640cb3b97abe0f1f78abaa74bcd3'
}
sources = pins.to_h do |file, sha|
  bytes = File.binread(File.join(ARGV.first, 'spec', file))
  abort 'Review changed Security Analytics schema' unless Digest::SHA256.hexdigest(bytes) == sha
  [file, YAML.safe_load(bytes)]
end

# Check only the response envelope. Never inspect items or follow external refs.
api = sources.fetch('namespaces/security_analytics.yaml')
expected = {
  'get_alerts' => ['2.4', 'alerts', 'GetAlertsResponse', 'total_alerts'],
  'get_findings' => ['2.4', 'findings', 'GetFindingsResponse', 'total_findings'],
  'search_finding_correlations' => ['2.7', 'findings', 'SearchFindingCorrelationsResponse', nil]
}
registry = File.readlines(File.join(__dir__, '..', 'docs', 'routes.tsv'), chomp: true)
entries = api.fetch('paths').map do |path, methods|
  abort 'Expected a single read operation' unless methods.keys == ['get']
  op = methods.fetch('get')
  id = op.fetch('operationId')
  name = id.delete_prefix('security_analytics.').delete_suffix('.0')
  added, list, response, total = expected.delete(name) || abort('Unexpected operation')
  abort 'Changed version' unless op.fetch('x-version-added') == added
  row = ["GET #{path}", id, added, 'unverified', '-'].join("\t")
  abort 'Recheck route evidence' unless registry.include?(row)

  key = "security_analytics.#{name}@200"
  abort 'Unexpected response' unless op.dig('responses', '200', '$ref') == "#/components/responses/#{key}"
  file = "schemas/security_analytics.#{list}.yaml"
  ref = api.dig('components', 'responses', key, 'content', 'application/json', 'schema', '$ref')
  abort 'Unexpected schema' unless ref == "../#{file}#/components/schemas/#{response}"
  schemas = sources.fetch(file).fetch('components').fetch('schemas')
  envelope = schemas.fetch(response)
  props = envelope.fetch('properties')
  keys = [list, total].compact.sort
  abort 'Changed envelope' unless envelope.fetch('required').sort == keys && props.keys.sort == keys
  array = props.fetch(list)
  if total
    abort 'Unexpected array reference' unless array['$ref'] == "#/components/schemas/#{list.capitalize}"
    array = schemas.fetch(list.capitalize)
    abort 'Changed count' unless props.fetch(total) == { 'type' => 'integer', 'format' => 'int32' }
  end
  abort 'Expected an array' unless array['type'] == 'array'
  [added.split('.').map(&:to_i), total]
end
abort 'Missing component' unless expected.empty?

# Synthetic version cutoffs. Count declared operations, never documents.
rows = ['2.3', '2.4', '2.6', '2.7', '3.9'].map do |release|
  cutoff = release.split('.').map(&:to_i)
  visible = entries.select { |added, _| (added <=> cutoff) <= 0 }
  [release, visible.size, visible.count { |_, total| total }]
end
abort 'Unexpected schema counts' unless rows.map { |r| r.drop(1) } == [[0, 0], [2, 2], [2, 2], [3, 2], [3, 2]]
puts "cutoff\tdeclared_reads\twith_required_total"
rows.each { |row| puts row.join("\t") }
