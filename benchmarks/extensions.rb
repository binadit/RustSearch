# Offline fixture. Exercise drift detection without touching the actual inventory.
require 'open3'
require 'tmpdir'
require 'fileutils'
require 'rbconfig'

abort 'Usage: ruby benchmarks/extensions.rb SPEC_ROOT' unless ARGV.length == 1
root = File.expand_path(ARGV.first)
Dir.mktmpdir do |dir|
  %w[extensions.rb routes.tsv extensions.tsv].each do |name|
    FileUtils.cp(File.join(__dir__, '..', 'docs', name), dir)
  end
  command = [RbConfig.ruby, File.join(dir, 'extensions.rb'), root]
  run = lambda do |mode, code, input = ''|
    out, err, result = Open3.capture3(*command, mode, stdin_data: input)
    abort "unexpected exit for #{mode}" unless result.exitstatus == code
    [out, err]
  end
  run.call('--check', 0)
  queries = ["POST /_plugins/_sql", "PUT /_plugins/_security/api/actiongroups",
             "GET /_plugins/_ism/explain", "GET /_plugins/_notifications/feature/test/{config_id}",
             "GET /_plugins/_missing"]
  report, = run.call('--select', 2, queries.join("\n"))
  rows = report.lines.drop(1).map { |line| line.chomp.split("\t") }
  abort 'bad version selection' unless rows.map { |r| r[2] } == %w[candidate future unknown deprecated unmatched]
  abort 'reflected unknown input' if report.include?('_missing')
  run.call('--select', 1)
  path = File.join(dir, 'routes.tsv')
  original = File.read(path)
  File.write(path, original.sub("sql.query.0\t1.0", "sql.query.0\t3.10"))
  _, error = run.call('--check', 1)
  abort 'upstream mismatch undetected' unless error.include?('routes.tsv')
  File.write(path, original)
  File.open(File.join(dir, 'extensions.tsv'), 'a') { |f| f.puts 'unexpected' }
  _, error = run.call('--check', 1)
  abort 'summary drift undetected' unless error.include?('extensions.tsv')
end
puts 'Extension inventory and drift checks passed.'
