# Standalone offline regression tests. Run from the checkout root.
require 'fileutils'
require 'tmpdir'
require 'open3'
require 'json'

def check(root, expected = nil, quiet: false)
  out, err, status = Open3.capture3(RbConfig.ruby, 'docs/coverage.rb', '--check', chdir: root)
  unless expected
    abort "Route check failed: #{err}" unless status.success?
    print out unless quiet
    return
  end
  abort "Expected #{expected}, received #{err}" unless status.exitstatus == 1 && err.include?(expected)
end

check(Dir.pwd)
Dir.mktmpdir do |root|
  FileUtils.mkdir_p(File.join(root, 'docs'))
  FileUtils.mkdir_p(File.join(root, 'benchmarks'))
  FileUtils.cp('docs/coverage.rb', File.join(root, 'docs'))
  # Keep fixture files independent so no failure can mutate the source tree.
  routes = File.read('docs/routes.tsv')
  probes = routes.lines.drop(1).map { |line| line.chomp.split("\t").last }.uniq - ['-']
  probes.each do |probe|
    abort 'Unexpected probe path' unless %r{\Abenchmarks/[a-zA-Z0-9._-]+\z}.match?(probe)
    File.write(File.join(root, probe), 'fixture')
  end
  api = JSON.parse(File.read('docs/openapi.json'))
  plan = File.read('docs/plan.md')
  registry = File.join(root, 'docs/routes.tsv')
  contract = File.join(root, 'docs/openapi.json')
  roadmap = File.join(root, 'docs/plan.md')
  File.write(registry, routes)
  File.write(contract, JSON.generate(api))
  File.write(roadmap, plan)
  check(root, quiet: true)

  File.write(registry, routes.lines.drop(1).join)
  check(root, 'header')
  File.write(registry, routes.lines[0...-1].join)
  check(root, 'digest')
  File.write(registry, routes.sub("\tpartial\t#{probes.first}", "\tunverified\t-"))
  check(root, 'Stale routes.tsv')
  File.write(registry, routes.sub(probes.first, probes.last))
  check(root, 'Stale routes.tsv')
  File.write(registry, routes)
  File.write(roadmap, plan.sub(/On main, (\d+) pairs/, 'On main, 1\1 pairs'))
  check(root, 'plan.md')
  File.write(roadmap, plan)
  api.fetch('paths').delete('/_stats/docs')
  File.write(contract, JSON.generate(api))
  check(root, 'Missing OpenAPI')
  api['paths']['/_stats/docs'] = {'get' => {}, 'put' => {}}
  File.write(contract, JSON.generate(api))
  check(root, 'Untracked OpenAPI')
  FileUtils.cp('docs/openapi.json', contract)
  FileUtils.rm(File.join(root, probes.first))
  check(root, 'Missing probe')
end
