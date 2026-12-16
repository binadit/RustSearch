# Offline, operation-level triage only. See extensions.md for the namespace rule.
require 'digest'
require 'yaml'

TARGET = [3, 9, 0].freeze
DIGEST = 'b2a781a563677a6a719a6d0bad3561cc1a9f5967e5a54ab1064eb21e691f8bc4'
METHODS = %w[get head post put patch delete options].freeze

def version(text)
  return unless text.is_a?(String) && /\A\d+\.\d+(?:\.\d+)?\z/.match?(text)
  parts = text.split('.').map(&:to_i)
  parts << 0 if parts.size == 2
  parts
end

def classification(op)
  added = version(op['x-version-added'])
  removed = version(op['x-version-removed'])
  deprecated = version(op['x-version-deprecated'])
  return 'unknown' unless added
  return 'unknown' if op.key?('x-version-removed') && !removed
  return 'unknown' if op.key?('x-version-deprecated') && !deprecated
  return 'unknown' if removed && (removed <=> added) <= 0
  return 'future' if (added <=> TARGET).positive?
  return 'removed' if removed && (removed <=> TARGET) <= 0
  return 'deprecated' if deprecated && (deprecated <=> TARGET) <= 0
  'candidate'
end

root, mode = ARGV
unless ARGV.length == 2 && %w[--tsv --check --select].include?(mode)
  abort 'Usage: ruby docs/extensions.rb SPEC_ROOT --tsv|--check|--select'
end
files = Dir.glob('*.yaml', base: File.join(root, 'spec/namespaces')).sort
digest = Digest::SHA256.new
sources = files.to_h do |name|
  data = File.binread(File.join(root, 'spec/namespaces', name))
  digest << name << "\0" << Digest::SHA256.hexdigest(data) << "\n"
  [File.basename(name, '.yaml'), data]
end
abort 'Unexpected upstream namespace digest' unless digest.hexdigest == DIGEST

routes = {}
extensions = {}
sources.each do |namespace, data|
  paths = YAML.safe_load(data, aliases: true).fetch('paths')
  grouped = paths.keys.any? { |p| p.start_with?('/_plugins/', '/_opendistro/') }
  paths.each do |path, methods|
    methods.each do |method, op|
      next unless METHODS.include?(method)
      key = "#{method.upcase} #{path}"
      abort 'Duplicate upstream route' if routes.key?(key)
      routes[key] = [op.fetch('operationId'), op['x-version-added'] || '-']
      extensions[key] = [namespace, classification(op)] if grouped
    end
  end
end

registry = File.readlines(File.join(__dir__, 'routes.tsv'), chomp: true)
abort 'Invalid routes.tsv header' unless registry.shift == %w[route operation added status evidence].join("\t")
registry.each do |line|
  key, operation, added, status, evidence, extra = line.split("\t", -1)
  abort 'Mismatch in routes.tsv' unless routes.delete(key) == [operation, added] && evidence && !extra
  next unless extensions.key?(key)
  abort 'Review changed extension evidence in routes.tsv' unless status == 'unverified' && evidence == '-'
end
abort 'Incomplete routes.tsv' unless routes.empty?

if mode == '--select'
  input = STDIN.read(65_537)
  abort 'Supply 1 to 256 method/path pairs within 64 KiB' if !input || input.bytesize > 65_536 ||
    !input.ascii_only? || !input.lines.size.between?(1, 256)
  puts "row\tnamespace\tclassification\tevidence"
  input.each_line.with_index(1) do |line, i|
    group, state = extensions.fetch(line.chomp, ['-', 'unmatched'])
    puts [i, group, state, group == '-' ? '-' : 'unverified'].join("\t")
  end
  exit 2 # No plugin route in this snapshot clears migration review.
end

states = %w[candidate deprecated future removed unknown]
rows = [%w[target namespace] + states + %w[unverified]]
extensions.values.group_by(&:first).sort.each do |namespace, entries|
  counts = entries.map(&:last).tally
  rows << [TARGET.join('.'), namespace, *states.map { |s| counts.fetch(s, 0) }, entries.length]
end
report = rows.map { |row| row.join("\t") + "\n" }.join
if mode == '--tsv'
  print report
else
  abort 'Stale extensions.tsv' unless File.read(File.join(__dir__, 'extensions.tsv')) == report
  puts "#{extensions.length} unverified operations across #{rows.length - 1} namespaces"
end
