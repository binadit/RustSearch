"""Validate the checked-in OpenAPI contract against a disposable local RustSearch CLI."""

import argparse
import gzip
from contextlib import closing, contextmanager
from http.client import HTTPConnection
import json
from pathlib import Path
import re
import secrets
import time
from selectors import DefaultSelector, EVENT_READ
import subprocess
from tempfile import TemporaryDirectory

from jsonschema import Draft202012Validator
from openapi_spec_validator import validate

SPEC = Path(__file__).resolve().parents[1] / "docs" / "openapi.json"
# Examples share the tickets index. Read after creating, before deleting.
ORDER = """
getServer ping health clusterHealth listIndices nodes localNode catNodes catClusterManager catMaster catPlugins catPendingTasks pendingTasks clusterSettings replicationStatus changeClusterMembers getAdmission headAdmission
putSearchPipeline getSearchPipeline listSearchPipelines deleteSearchPipeline
putPipeline getPipeline listPipelines getInlineSimulation postInlineSimulation getIngestSimulation postIngestSimulation deletePipeline
putComponentTemplate postComponentTemplate componentTemplateExists getComponentTemplate listComponentTemplates
putTemplate postTemplate templateExists getTemplate listTemplates catTemplates catNamedTemplate simulateIndexTemplate simulateTemplate simulateNamedTemplate deleteTemplate deleteComponentTemplate
putOlderTemplate postOlderTemplate olderTemplateExists getOlderTemplate listOlderTemplates deleteOlderTemplate
createIndex getIndex indexExists getMapping getFieldMapping getGlobalFieldMapping getMappings getSettings getNamedSettings getNamedSetting globalSettings globalNamedSettings resolveIndex putMapping postMapping putMappings postMappings getFieldCaps postFieldCaps getRankEval postRankEval getStoredTermVectors postStoredTermVectors getSuppliedTermVectors postSuppliedTermVectors getMultiTermVectors postMultiTermVectors getGlobalMultiTermVectors postGlobalMultiTermVectors catHealth catShards catIndexShards catSegments catIndexSegments indexHealth getGlobalFieldCaps postGlobalFieldCaps globalMapping globalMappings getAnalyze postAnalyze getGlobalAnalyze postGlobalAnalyze indexDocument postIndexDocument addDocument
putCreateDocument postCreateDocument getDocument getSource getDocStats getGlobalDocStats getStats getGlobalStats getNodeStats getClusterStats getSearchShards postSearchShards getGlobalSearchShards postGlobalSearchShards clearCache clearGlobalCache getNodeMetric getNodeIndexMetric getNamedNodeStats getNamedNodeMetric getNamedNodeIndexMetric getNamedClusterStats getClusterMetric getClusterIndexMetric getRemoteInfo catAllocation catNodeAllocation catSegmentReplication catIndexSegmentReplication catNodeAttributes catFielddata catNamedFielddata getRecovery getGlobalRecovery catRecovery catIndexRecovery getShardStores getGlobalShardStores getExplain postExplain documentExists sourceExists listNamedIndices getSegments getGlobalSegments postForceMerge postGlobalForceMerge postFlush getFlush postGlobalFlush getGlobalFlush postRefresh getRefresh postGlobalRefresh getGlobalRefresh
getMultiGet postMultiGet updateDocument putBulk postBulk
getSearch postSearch getSearchTemplate postSearchTemplate getMultiSearchTemplate postMultiSearchTemplate getGlobalMultiSearchTemplate postGlobalMultiSearchTemplate getRenderTemplate postRenderTemplate putStoredTemplate postStoredTemplate getStoredTemplate getNamedRenderTemplate postNamedRenderTemplate deleteStoredTemplate catCount catIndexCount openPit getPitPage postPitPage closePit listPits closeAllPits getScrollPage postScrollPage clearScroll getMultiSearch postMultiSearch getCount postCount getGlobalCount postGlobalCount getValidateQuery postValidateQuery getGlobalValidateQuery postGlobalValidateQuery getScrollPath postScrollPath clearScrollPath deleteByQuery updateByQuery postReindex getTask cancelTask cancelTasks listTasks catTasks putDirectAlias postDirectAlias deleteDirectAlias putDirectAliases postDirectAliases putBodyAlias putNamedAlias postNamedAlias putIndexAlias putNamedAliases postNamedAliases putIndexAliases deleteDirectAliases changeAliases catAliases catNamedAlias getAlias aliasExists listAliases listAllAliases listIndexAliases headListIndexAliases getIndexAlias headGetIndexAlias rollover autoRollover getGlobalMultiSearch postGlobalMultiSearch getGlobalMultiGet postGlobalMultiGet putGlobalBulk postGlobalBulk deleteDocument putRepository postRepository listRepositories getRepository putSnapshot postSnapshot getSnapshot getSnapshotStatus getSnapshotIndexStatus listRunningSnapshots listRepositoryRunningSnapshots catRepositories catSnapshots cloneSnapshot verifyRepository restoreSnapshot deleteSnapshot cleanupRepository deleteRepository addBlock putClone postClone putSettings putGlobalSettings closeIndex openIndex deleteIndex createDataStream getDataStream listDataStreams getStreamStats listStreamStats streamRetention deleteDataStream
""".split()


@contextmanager
def local_server(binary):
    with TemporaryDirectory(prefix="rustsearch-contract-") as directory:
        root = Path(directory)
        auth = root / "tokens"
        tokens = {grant: secrets.token_hex(32) for grant in
                  ("admin", "monitor", "read:{index}", "write:{index}", "read:other", "write:other",
                   "read:{index} write:{index}")}
        auth.touch(mode=0o600)
        auth.write_text("".join(
            f"{token} {grant.format(index='tickets')}\n" for grant, token in tokens.items()
        ), encoding="ascii")
        (root / "backups").mkdir()
        command = [binary, "--auth-file", auth, "--data", root / "data", "--backup-root", root / "backups",
                   "--bind", "127.0.0.1:0"]
        with subprocess.Popen(command, stdout=subprocess.PIPE, text=True) as server:
            try:
                with DefaultSelector() as selector:
                    selector.register(server.stdout, EVENT_READ)
                    if not selector.select(timeout=10):
                        raise TimeoutError("RustSearch startup timed out")
                line = server.stdout.readline().strip()
                address = re.fullmatch(r"RustSearch listening on http://127\.0\.0\.1:(\d+)", line)
                if not address:
                    raise RuntimeError("Expected a loopback listener on an ephemeral port")
                yield int(address[1]), tokens
            finally:
                server.terminate()
                try:
                    server.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    server.kill()
                    server.wait()


def call(port, method, url, body, media, token, compress, extra=None):
    headers = {"Content-Type": media} if media else {}
    if extra:
        headers.update(extra)
    if compress:
        headers["Accept-Encoding"] = "gzip"
    if compress and body is not None:
        headers["Content-Encoding"] = "gzip"
        body = gzip.compress(body)
    if token:
        headers["Authorization"] = "Bearer " + token
    with closing(HTTPConnection("127.0.0.1", port, timeout=10)) as client:
        client.request(method, url, body, headers)
        response = client.getresponse()
        data = response.read()
        encoding = response.getheader("Content-Encoding", "identity")
        if encoding == "gzip" and compress:
            data = gzip.decompress(data)
        elif encoding != "identity":
            raise AssertionError(f"Unexpected response encoding: {encoding}")
        return response.status, data


def check_operation(spec, port, tokens, path, method, operation, compress, state):
    name = operation["operationId"]
    url = path.format(node_id="_local", metric="indices", index_metric="docs", task_id=state.get("task", "local:1"), scroll_id=state.get("scroll", ""), block="write", target="unused", target_snapshot="third", fields="subject,open,absent", repository="daily", snapshot="second" if name in ("postSnapshot", "deleteSnapshot") else "first", alias="current", new_index="tickets-fresh", index="tickets-copy" if name in ("getIndexAlias", "headGetIndexAlias") else "tickets", name="current", id=name if "CreateDocument" in name else "1")

    if name in ("createDataStream", "getDataStream", "getStreamStats", "deleteDataStream", "streamRetention"):
        url = path.format(name="audit-events")
    if name in ("catAliases","catNamedAlias"):
        url+="?format=json" if name=="catAliases" else "?format=json&h=a,i,w"
    if name == "addBlock":
        url = path.format(index="tickets", block="write")
    if name in ("putClone", "postClone"):
        url = path.format(index="tickets", target=name.lower())
    if name in ("catTemplates","catNamedTemplate"):
        url+="?format=json"
    if name in ("catNodes","catClusterManager","catMaster","catPlugins","catPendingTasks","catHealth","catShards","catIndexShards","catSegments","catIndexSegments","catTasks","catAllocation","catNodeAllocation","catSegmentReplication","catIndexSegmentReplication","catNodeAttributes","catFielddata","catNamedFielddata","catRecovery","catIndexRecovery","catRepositories","catSnapshots"):
        url += "?format=json"
    if name in ("catCount","catIndexCount"):
        url += "?format=json" if name=="catCount" else "?format=json&h=count"
    if name == "listNamedIndices":
        url+="?format=json&h=i,dc,h,s"
    if name == "postGlobalBulk":
        pipeline = {"processors":[{"uppercase":{"field":"subject"}}]}
        status, _ = call(port,"PUT","/_ingest/pipeline/labels",json.dumps(pipeline).encode(),"application/json",tokens["admin"],compress)
        if status != 200:
            raise AssertionError("Could not install batch pipeline")
        url += "?pipeline=labels"
    if name == "createDataStream":
        fixture = {"index_patterns":["audit-events"],"data_stream":{},"template":{"mappings":{"properties":{"@timestamp":{"type":"date"},"rank":{"type":"long"}}}}}
        status, _ = call(port,"PUT","/_index_template/events",json.dumps(fixture).encode(),"application/json",tokens["admin"],compress)
        if status != 200:
            raise AssertionError("Could not install stream template")
    if name == "autoRollover":
        fixture = {"mappings":{"properties":{"tag":{"type":"keyword"}}}}
        add = {"actions":[{"add":{"index":"history-7","alias":"history","is_write_index":True}}]}
        for verb,endpoint,value in [("PUT","/history-7",fixture),("POST","/_aliases",add)]:
            status,_ = call(port,verb,endpoint,json.dumps(value).encode(),"application/json",tokens["admin"],compress)
            if status != 200:
                raise AssertionError("Could not install numbered write alias")
        url=path.format(alias="history")+"?dry_run=true"
    if name == "rollover":
        url += "?dry_run=true"
    if name == "cancelTasks":
        url += "?actions=*reindex"
    if name == "openPit":
        url += "?keep_alive=30s"
    if name in ("getFieldCaps","postFieldCaps","getGlobalFieldCaps","postGlobalFieldCaps"):
        url += "?fields=open,subject"
    if name in ("getValidateQuery","postValidateQuery"):
        url += "?explain=true"
    if name == "simulateIndexTemplate":
        url = path.format(name="orders-test")
    def check(schema, instance):
        Draft202012Validator({"components": spec["components"], **schema}).validate(instance)

    if name == "getSearch":
        geo = {"geo_distance":{"distance":"1.5km","location":{"lat":52.0,"lon":4.9}}}
        for relation_name, param, kind in [("has_parent","parent_type","parent"),("has_child","type","child")]:
            relation = {relation_name:{param:kind,"query":{"term":{"state":"live"}}}}
            check({"$ref":"#/components/schemas/Query"}, relation)
            check({"$ref":"#/components/schemas/Query"}, {"bool":{"filter":[relation]}})
        check({"$ref":"#/components/schemas/Query"}, geo)
        check({"$ref":"#/components/schemas/Query"}, {"bool":{"filter":[geo]}})
        radius = Draft202012Validator(spec["components"]["schemas"]["GeoDistanceQuery"])
        for patch in [{"distance":"1mi"},{"location":{"lat":91,"lon":0}},
                      {"location":[0,0]},{"extra":{"lat":0,"lon":0}}]:
            if radius.is_valid({"geo_distance":{**geo["geo_distance"],**patch}}):
                raise AssertionError("Invalid geo distance accepted by schema")
        day = Draft202012Validator(spec["components"]["schemas"]["DateHistogramAggregation"])
        for zone,interval,valid in [
            ("Europe/Amsterdam", {"calendar_interval":"day"}, True),
            ("America/New_York", {"calendar_interval":"1d"}, True),
            ("Europe/London", {"fixed_interval":"1d"}, False),
            ("Europe/Berlin", {"calendar_interval":"hour"}, False),
            ("Pacific/Apia", {"calendar_interval":"day"}, False),
            ("+01:00", {"fixed_interval":"24h"}, True),
        ]:
            if day.is_valid({"date_histogram":{"field":"date","time_zone":zone,**interval}}) != valid:
                raise AssertionError("Unexpected date histogram zone contract")

    if name == "putGlobalBulk":
        for verb in ("GET","POST"):
            status, data = call(port,verb,"/tickets,tickets-copy/_count",b'{"query":{"term":{"open":true}}}',"application/json",tokens["admin"],compress)
            result = json.loads(data)
            check({"$ref":"#/components/schemas/CountResponse"},result)
            if status != 200 or result["count"] != 12 or result["_shards"] != {"total":2,"successful":2,"failed":0}:
                raise AssertionError("Unexpected multi-index count")
            query = {"sort":[{"minutes":"asc"},{"_id":"asc"},{"_index":"asc"}],"size":2}
            check({"$ref":"#/components/schemas/MultiIndexRequest"},query)
            status, data = call(port,verb,"/tickets,tickets-copy/_search",json.dumps(query).encode(),"application/json",tokens["admin"],compress)
            result = json.loads(data)
            check({"$ref":"#/components/schemas/MultiIndexResponse"},result)
            if status != 200 or [row["sort"] for row in result["hits"]["hits"]] != [[5,"1","tickets"],[5,"1","tickets-copy"]]:
                raise AssertionError("Unexpected multi-index page")
    if name in ("getScrollPath", "getTask"):
        # Start what these operations read: a scroll and work without a waiting client.
        verb, target, start = ("POST", "/tickets/_search?scroll=30s", {"size":1,"sort":[{"minutes":"asc"},{"_id":"asc"}]}) if name == "getScrollPath" else ("POST", "/_reindex?wait_for_completion=false", {"source":{"index":"tickets"},"dest":{"index":"tickets-task"}})
        code, raw = call(port, verb, target, json.dumps(start).encode(), "application/json", tokens["admin"], compress)
        started = json.loads(raw)
        if code != 200:
            raise AssertionError(f"Could not prepare {name}: {started}")
        if name == "getScrollPath":
            state["scroll"] = started["_scroll_id"]
        else:
            check({"$ref":"#/components/schemas/TaskStarted"}, started)
            state["task"] = started["task"]
        url = path.format(scroll_id=state.get("scroll"), task_id=state.get("task"))
    if name == "getTask":
        for _ in range(200):
            code, raw = call(port, method, url, None, None, tokens["admin"], compress)
            check({"$ref":"#/components/schemas/TaskResult"}, json.loads(raw))
            if json.loads(raw)["completed"]:
                break
            time.sleep(0.05)
        if json.loads(raw).get("response", {}).get("created", 0) < 1:
            raise AssertionError("Expected a finished copy")
        call(port, "DELETE", "/tickets-task", None, None, tokens["admin"], compress)
    body = media = None
    if "requestBody" in operation:
        (media, content), = operation["requestBody"]["content"].items()
        example = content["example"]
        if name in ("getPitPage","postPitPage"):
            example = {**example, "pit":{"id":state["pit"]}}
        if name=="getScrollPage":
            initial={"size":1,"sort":[{"minutes":"asc"},{"_id":"asc"}]}
            for verb in ("GET","POST"):
                for grant in tokens:
                    code,raw=call(port,verb,"/tickets/_search?scroll=30s",json.dumps(initial).encode(),"application/json",tokens[grant],compress)
                    if grant!="admin":
                        if code!=403:
                            raise AssertionError("Expected admin-only scroll")
                        continue
                    first=json.loads(raw)
                    check({"$ref":"#/components/schemas/ScrollResults"},first)
                    if code!=200 or first["hits"]["hits"][0]["_id"]!="1":
                        raise AssertionError("Unexpected scroll start")
                    state["scroll"]=first["_scroll_id"]
                    if verb=="GET":
                        code,raw=call(port,"DELETE","/_search/scroll",json.dumps({"scroll_id":[state["scroll"]]}).encode(),"application/json",tokens[grant],compress)
                        check({"$ref":"#/components/schemas/ScrollClosed"},json.loads(raw))
        if name in ("getScrollPage","postScrollPage"):
            example={**example,"scroll_id":state["scroll"]}
        if name=="clearScroll":
            example={"scroll_id":[state.pop("scroll")]}
        if name == "closePit":
            example = {"pit_id":[state["pit"]]}
        check(content["schema"], example)
        text = example if media == "application/x-ndjson" else json.dumps(example)
        if "MultiSearch" in name:
            lines = text.splitlines()
            if not text.endswith("\n") or len(lines) % 2:
                raise AssertionError(f"{name}: expected newline-terminated header/body pairs")
            for line in lines[1::2]:
                kind = "TemplateRequest" if "Template" in name else "SearchRequest"
                check(spec["components"]["schemas"][kind], json.loads(line))
        body = text.encode("utf-8")

    required = operation["x-required-grant"]
    for grant in [None, *tokens]:
        # A token with more grants than the operation needs passes as well.
        if grant in ("admin", required) or (grant and required in grant.split()):
            continue
        status, _ = call(port, method, url, body, media, tokens.get(grant), compress)
        expected = 403 if grant else 401
        if status != expected or str(status) not in operation["responses"]:
            raise AssertionError(f"{name} with grant {grant}: expected {expected}, got {status}")

    if name == "changeClusterMembers":
        # Outside a write group the route only explains itself. The cluster
        # tests and the replacement probe exercise the change.
        check({"$ref":"#/components/schemas/ClusterMemberChange"}, {"add":{"id":4,"peer":"127.0.0.1:19304","http":"127.0.0.1:19204"}})
        for invalid in ({"add":{"id":4}}, {"remove":0}, {"add":{"id":4,"peer":"a","http":"b"},"remove":3}, {}):
            if Draft202012Validator({"components": spec["components"], "$ref":"#/components/schemas/ClusterMemberChange"}).is_valid(invalid):
                raise AssertionError("Invalid member change accepted by schema")
        status, data = call(port, method, url, body, media, tokens[required], compress)
        if status != 400 or "400" not in operation["responses"]:
            raise AssertionError(f"{name} outside a write group: unexpected HTTP {status}")
        check({"$ref":"#/components/schemas/ApiError"}, json.loads(data))
        return
    if name == "cancelTask":
        # The task has ended. Server tests stop one that runs.
        status, data = call(port, method, url, None, None, tokens[required], compress)
        if status != 404 or "404" not in operation["responses"]:
            raise AssertionError(f"{name} of a finished task: unexpected HTTP {status}")
        check({"$ref":"#/components/schemas/ApiError"}, json.loads(data))
        return
    extra = None
    if name == "deleteDataStream":
        def backing_ids():
            code, raw = call(port,"GET",url,None,None,tokens["admin"],compress)
            meta=json.loads(raw)
            check({"$ref":"#/components/schemas/Streams"},meta)
            if code != 200:
                raise AssertionError("Missing stream")
            return [r["index_uuid"] for r in meta["data_streams"][0]["indices"]]
        previous,=backing_ids()
        opt={"If-Match":json.dumps(previous),"X-RustSearch-Stream-Rollover":"true"}
        endpoint="/audit-events/_rollover"
        code,raw=call(port,"POST",endpoint,None,None,tokens["admin"],compress,opt)
        result=json.loads(raw)
        check(spec["paths"]["/{alias}/_rollover"]["post"]["responses"]["200"]["content"]["application/json"]["schema"],result)
        if code!=200 or not result["rolled_over"]:
            raise AssertionError("Stream did not rotate")
        if call(port,"POST",endpoint,None,None,tokens["admin"],compress,opt)[0]!=412:
            raise AssertionError("Duplicate stream rollover")
        first,last=backing_ids()
        if first!=previous or first==last:
            raise AssertionError("Invalid backing UUIDs")
        code,raw=call(port,"GET",url+"/_stats",None,None,tokens["admin"],compress)
        check({"$ref":"#/components/schemas/StreamStats"},json.loads(raw))
        if code!=200 or json.loads(raw)["backing_indices"]!=2:
            raise AssertionError("Expected two backing indexes")
        retention="/_rustsearch/streams/audit-events/retention"
        headers={"If-Match":json.dumps(last),"X-RustSearch-Stream-Retention":"true"}
        init={"dry_run":False,"keep_for_days":30,"action":"initialize","candidate_uuid":first}
        for payload,guard,expected_action in [({"keep_for_days":30},None,"initialize"),(init,headers,"initialize"),({"keep_for_days":30},None,"wait")]:
            check({"$ref":"#/components/schemas/RetentionRequest"},payload)
            code,raw=call(port,"POST",retention,json.dumps(payload).encode(),"application/json",tokens["admin"],compress,guard)
            result=json.loads(raw)
            check({"$ref":"#/components/schemas/RetentionResponse"},result)
            if code!=200 or result["action"]!=expected_action or result["candidate_uuid"]!=first:
                raise AssertionError("Unexpected stream retention action")
        extra={"If-Match":json.dumps(last)}
    status, data = call(port, method, url, body, media, tokens[required], compress, extra)
    if status not in (200, 201) or str(status) not in operation["responses"]:
        raise AssertionError(f"{name} with {required}: unexpected HTTP {status}")
    if method == "HEAD":
        if data:
            raise AssertionError(f"{name}: HEAD returned a body")
        return
    response = json.loads(data)
    schema = operation["responses"][str(status)]["content"]["application/json"]["schema"]
    check(schema, response)
    if name == "getMapping":
        state["mapping"]=response
    if name in ("putMapping","postMapping","putMappings","postMappings"):
        code, raw = call(port,"GET","/tickets/_mapping",None,None,tokens["admin"],compress)
        current = json.loads(raw)
        added = {"putMapping":"priority","postMapping":"team","putMappings":"queue","postMappings":"sla"}[name]
        if code != 200 or added not in current["tickets"]["mappings"]["properties"]:
            raise AssertionError(f"{name}: field was not added")
        state["mapping"]=current
    if name in ("getFieldMapping", "getGlobalFieldMapping"):
        props = state["mapping"]["tickets"]["mappings"]["properties"]
        fields = {f: {"full_name": f, "mapping": {f: props[f]}} for f in ("subject", "open")}
        if response != {"tickets": {"mappings": fields}}:
            raise AssertionError("Unexpected selection of field mappings")
    if name in ("globalMapping","globalMappings","getMappings") and response.get("tickets")!=state["mapping"]["tickets"]:
        raise AssertionError("Unexpected ticket mapping")
    if name in ("postGlobalCount","getGlobalCount"):
        stats=response["_shards"]
        if response["count"]<1 or not stats["total"] or stats["total"]!=stats["successful"]:
            raise AssertionError("Unexpected global count")
    if name in ("getSegments","getGlobalSegments"):
        reader,=response["indices"]["tickets"]["shards"]["0"]
        segments=reader["segments"]
        if not segments or reader["num_search_segments"]!=len(segments) or sum(row["num_docs"] for row in segments.values())<1:
            raise AssertionError("Unexpected ticket segment statistics")
    if name == "listNamedIndices":
        row,=response
        if row["i"]!="tickets" or int(row["dc"])<1 or row["s"]!="open" or row["h"]!="green":
            raise AssertionError("Unexpected named CAT index")
    if name in ("postGlobalRefresh","getGlobalRefresh","postFlush","getFlush","postGlobalFlush","getGlobalFlush"):
        stats=response["_shards"]
        if not stats["total"] or stats["total"]!=stats["successful"]:
            raise AssertionError("Unexpected refresh counts")
    if name in ("catAliases","catNamedAlias"):
        keys=["alias","index","is_write_index"] if name=="catAliases" else ["a","i","w"]
        row,=response
        if [row[k] for k in keys] != ["current","tickets-copy","true"]:
            raise AssertionError("Unexpected alias binding")
    if name in ("catCount","catIndexCount"):
        row,=response
        if name=="catCount":
            if set(row)!={"epoch","timestamp","count"}:
                raise AssertionError("Expected CAT clock columns")
            state["live_count"]=row["count"]
        elif row!={"count":state.pop("live_count")} or int(row["count"])<=0:
            raise AssertionError("Expected identical single-index count")
    if name == "listStreamStats":
        event={"@timestamp":"2026-03-19T13:45:00Z","rank":1}
        status,data=call(port,"PUT","/audit-events/_create/evt",json.dumps(event).encode(),"application/json",tokens["admin"],compress)
        check({"$ref":"#/components/schemas/WriteResponse"},json.loads(data))
        if status != 201:
            raise AssertionError("Could not append stream event")
        for keys in [[],[{"rank":"asc"},{"_id":"asc"},{"_index":"asc"}]]:
            body={"sort":keys} if keys else {}
            status,data=call(port,"POST","/audit-events/_search",json.dumps(body).encode(),"application/json",tokens["admin"],compress)
            result=json.loads(data)
            check({"$ref":"#/components/schemas/"+("MultiIndexResponse" if keys else "SearchResponse")},result)
            hit,=result["hits"]["hits"]
            if status != 200 or hit["_index"] != ".ds-audit-events-000001" or (keys and hit["sort"] != [1,"evt",hit["_index"]]):
                raise AssertionError("Unexpected stream backing")
    if name == "deleteDataStream":
        status, _ = call(port,"GET",url,None,None,tokens["admin"],compress)
        if status != 404 or response != {"acknowledged":True}:
            raise AssertionError("Retired stream still visible")
    if name in ("getStreamStats","listStreamStats"):
        row, = response["data_streams"]
        if row["data_stream"] != "audit-events" or row["maximum_timestamp"] != 0 or response["total_store_size_bytes"] != row["store_size_bytes"]:
            raise AssertionError("Unexpected empty stream statistics")
    if name in ("getDataStream","listDataStreams"):
        row, = response["data_streams"]
        if row["name"] != "audit-events" or row["template"] != "events" or row["indices"][0]["index_name"] != ".ds-audit-events-000001":
            raise AssertionError("Unexpected stream metadata")
    if name == "openPit":
        state["pit"] = response["pit_id"]
    if name == "clearScrollPath":
        state.pop("scroll")
    if name in ("getScrollPage","postScrollPage","getScrollPath","postScrollPath"):
        if state["scroll"]==response["_scroll_id"]:
            raise AssertionError("Scroll identifier must rotate")
        state["scroll"]=response["_scroll_id"]
    if name in ("getPitPage","postPitPage"):
        if response["pit_id"] != state["pit"] or response["hits"]["hits"][0]["sort"] != [5,"1"]:
            raise AssertionError("Unexpected PIT page")
    if name == "closePit" and response["pits"][0]["pit_id"] != state.pop("pit"):
        raise AssertionError("Unexpected PIT close")
    # The bulk examples index one ticket with minutes [5, 15, 15].
    expected = {"count": 3, "min": 5, "max": 15, "sum": 35, "avg": 35 / 3}
    if name in ("getExplain", "postExplain"):
        if not response["matched"] or response["explanation"]["value"] <= 0:
            raise AssertionError("Expected a positive score for printer")
    if name == "getExplain":
        state["base_score"] = response["explanation"]["value"]
    if name == "postExplain":
        expected_score = 3 * state.pop("base_score")
        if abs(response["explanation"]["value"] - expected_score) > expected_score * 1e-5:
            raise AssertionError("Expected three times the unweighted score")
    if name in ("getDocStats", "getGlobalDocStats"):
        if response["indices"]["tickets"]["primaries"]["docs"]["count"] < 1:
            raise AssertionError("Expected live tickets")
    if name in ("getAnalyze","postAnalyze","getGlobalAnalyze","postGlobalAnalyze"):
        if [t["token"] for t in response["tokens"]] != ["printer","offline"]:
            raise AssertionError("Unexpected token stream")
        decompound={"text":"Werkbank","tokenizer":"standard","filter":["lowercase",{"type":"dictionary_decompounder","word_list":["werk","bank"]}]}
        check({"$ref":"#/components/schemas/DecompoundRequest"},decompound)
        code,raw=call(port,method,url,json.dumps(decompound).encode(),"application/json",tokens[required],compress)
        result=json.loads(raw)
        check({"$ref":"#/components/schemas/AnalyzeResponse"},result)
        if code!=200 or [t["token"] for t in result["tokens"]]!=["werkbank","werk","bank"]:
            raise AssertionError("Unexpected compound tokens")
    if name in ("getComponentTemplate", "listComponentTemplates"):
        entries = response["component_templates"]
        if len(entries) != 1 or entries[0]["name"] != "current" or entries[0]["component_template"]["template"]["mappings"]["properties"]["sku"]["type"] != "keyword":
            raise AssertionError("Unexpected component template")
    if name in ("simulateIndexTemplate", "simulateTemplate", "simulateNamedTemplate") and response["template"]["mappings"]["properties"]["sku"]["type"] != "keyword":
        raise AssertionError("Unexpected simulated mapping")
    if name in ("getTemplate", "listTemplates"):
        if response["index_templates"][0]["index_template"]["composed_of"] != ["current"]:
            raise AssertionError("Expected component reference")
        entries = response["index_templates"]
        if len(entries) != 1 or entries[0]["name"] != "current" or entries[0]["index_template"]["priority"] != 2:
            raise AssertionError("Unexpected index template")
    if name in ("listAliases","listAllAliases") and response["tickets-copy"]["aliases"] != {"current":{"is_write_index":True}}:
        raise AssertionError("Unexpected alias inventory")
    if name == "autoRollover" and (not response["dry_run"] or response["rolled_over"] or response["old_index"] != "history-7" or response["new_index"] != "history-000008"):
        raise AssertionError("Unexpected numbered rollover preview")
    if name == "rollover" and (not response["dry_run"] or response["rolled_over"] or response["old_index"] != "tickets-copy" or response["new_index"] != "tickets-fresh"):
        raise AssertionError("Unexpected rollover preview")
    if name == "listIndexAliases" and response != {"tickets":{"aliases":{}}}:
        raise AssertionError("Expected index without aliases")
    if name in ("getIndexAlias","getAlias") and response != {"tickets-copy":{"aliases":{"current":{"is_write_index":True}}}}:
        raise AssertionError("Unexpected alias target")
    if name == "postReindex":
        if not response["created"] or response["total"] != response["created"] or response["failures"]:
            raise AssertionError("Reindex did not copy every document")
    if name == "getSearch" and not (response["_rustsearch"]["approximate"] and response["hits"]["hits"]):
        raise AssertionError("Expected marked fuzzy and autocomplete candidates with phrase proximity")
    if name in ("getSearch","postSearch"):
        grouped={"query":{"term":{"device":"printer"}},"collapse":{"field":"device"},"sort":[{"minutes":"asc"},{"_id":"asc"}]}
        check({"$ref":"#/components/schemas/SearchRequest"},grouped)
        code,raw=call(port,method,"/tickets/_search",json.dumps(grouped).encode(),"application/json",tokens[required],compress)
        result=json.loads(raw)
        check({"$ref":"#/components/schemas/SearchResponse"},result)
        hit,=result["hits"]["hits"]
        if code!=200 or hit["fields"]!={"device":["printer"]} or hit["sort"]!=[5,"1"] or hit["_score"] is not None:
            raise AssertionError("Unexpected group representative")
        page={"sources":[{"tag":{"terms":{"field":"device","order":"asc"}}}],"size":1}
        for attempt in range(32):
            request={"size":0,"aggs":{"devices":{"composite":page}}}
            check({"$ref":"#/components/schemas/SearchRequest"},request)
            code,raw=call(port,method,"/tickets/_search",json.dumps(request).encode(),"application/json",tokens[required],compress)
            result=json.loads(raw)
            check({"$ref":"#/components/schemas/SearchResponse"},result)
            group=result["aggregations"]["devices"]
            if code!=200 or not group["buckets"]:
                if code!=200 or not attempt or "after_key" in group:
                    raise AssertionError("Unexpected empty composite page")
                break
            if group["after_key"]!=group["buckets"][-1]["key"]:
                raise AssertionError("Unexpected composite cursor")
            page["after"]=group["after_key"]
        else:
            raise AssertionError("Composite traversal failed to terminate")
        suggestion={"suggest":{"spell":{"text":"printr","term":{"field":"subject"}}}}
        check({"$ref":"#/components/schemas/SuggestionRequest"},suggestion)
        code,raw=call(port,method,"/tickets/_search",json.dumps(suggestion).encode(),"application/json",tokens[required],compress)
        result=json.loads(raw)
        check({"$ref":"#/components/schemas/SuggestionResponse"},result)
        if code!=200 or result["suggest"]["spell"][0]["options"][0]["text"]!="printer":
            raise AssertionError("Missing printer suggestion")
    if name == "postSearch":
        fixture={"mappings":{"properties":{"variants":{"type":"nested","properties":{"label":{"type":"keyword"}}}}}}
        endpoint="/nested-example"
        for verb,path_part,value in (("PUT","",fixture),("PUT","/_doc/1",{"variants":[{"label":["a","a"]},{"label":"b"}]})):
            code,_=call(port,verb,endpoint+path_part,json.dumps(value).encode(),"application/json",tokens["admin"],compress)
            if code not in (200,201):
                raise AssertionError("Could not prepare nested example")
        agg={"nested":{"path":"variants"},"aggs":{"labels":{"terms":{"field":"variants.label"}}}}
        request={"size":0,"aggs":{"skus":agg}}
        check({"$ref":"#/components/schemas/SearchRequest"},request)
        code,raw=call(port,"POST",endpoint+"/_search",json.dumps(request).encode(),"application/json",tokens["admin"],compress)
        result=json.loads(raw)
        check({"$ref":"#/components/schemas/SearchResponse"},result)
        skus=result["aggregations"]["skus"]
        if code!=200 or skus["doc_count"]!=2 or [(b["key"],b["doc_count"]) for b in skus["labels"]["buckets"]]!=[("a",1),("b",1)]:
            raise AssertionError("Unexpected nested aggregation")
        if call(port,"DELETE",endpoint,None,None,tokens["admin"],compress)[0]!=200:
            raise AssertionError("Failed to clear nested example")
        metrics = response["aggregations"]
        bands = [(b["key"], b["doc_count"]) for b in metrics["bands"]["buckets"]]
        if bands != [(0, 1), (10, 1), (20, 0)]:
            raise AssertionError("Unexpected histogram counts")
        buckets=metrics["bands"]["buckets"]
        if [b["running"]["value"] for b in buckets] != [1,2,2] or "change" in buckets[0] or [b["change"]["value"] for b in buckets[1:]] != [0,-1]:
            raise AssertionError("Unexpected cumulative sum or derivative")
        for kind, expected_bucket in [("sum",{"value":2}),("avg",{"value":2/3}),("min",{"value":0,"keys":["20.0"]}),("max",{"value":1,"keys":["0.0","10.0"]})]:
            if metrics[kind+"_bucket_result"] != expected_bucket:
                raise AssertionError("Unexpected histogram pipeline result")
        if not any(item["sort"] == [5, "1"] and item["_score"] is None for item in response["hits"]["hits"]):
            raise AssertionError("Expected stable cursor on ticket 1")
        if metrics["printers"] != {"doc_count": 1, "duration": expected}:
            raise AssertionError("Unexpected printer count or duration")
        if metrics["stats_minutes"] != expected:
            raise AssertionError("Unexpected ticket duration statistics")
        for key, value in expected.items():
            field = "value_count" if key == "count" else key
            if metrics[field + "_minutes"]["value"] != value:
                raise AssertionError(f"Incorrect {field} metric")
    if "MultiSearchTemplate" in name:
        for item in response["responses"]:
            if item["status"] != 200 or not item["hits"]["hits"]:
                raise AssertionError(f"{name}: expected hits from both templates")
    elif "MultiSearch" in name:
        items = response["responses"]
        statuses = [200, 200, 404] if "Global" in name else [200, 200]
        if "Global" in name and items[0]["hits"]["hits"][0]["_index"] != "tickets-copy":
            raise AssertionError("Global batch did not resolve alias")
        if [item["status"] for item in items] != statuses:
            raise AssertionError(f"{name}: expected two successful searches")
        if items[1]["aggregations"]["duration"] != expected:
            raise AssertionError(f"{name}: missing or incorrect ticket statistics")
    if "GlobalMultiGet" in name:
        found, missing, unknown = response["docs"]
        if found["_index"] != "tickets-copy" or not found["found"] or missing["found"]:
            raise AssertionError("Unexpected multi-get result")
        if unknown["error"]["type"] != "index_not_found_exception":
            raise AssertionError("Missing index must return an item error")
    if "Simulation" in name:
        first, second = response["docs"]
        expected = {"name": "printer"}
        if "Inline" in name:
            expected["stock"] = 7
            expected["@timestamp"] = "2026-03-19T13:45:00+01:00"
        if first["doc"]["_source"] != expected or "error" not in second:
            raise AssertionError("Unexpected ingest simulation")
    if name == "postGlobalBulk":
        for target in ("tickets","tickets-copy"):
            status, source = call(port,"GET",f"/{target}/_source/global",None,None,tokens["admin"],compress)
            if status != 200 or json.loads(source)["subject"] != "PRINTER ONLINE":
                raise AssertionError("Expected transformed subject in each index")
    if "GlobalBulk" in name:
        items = [row["index"] for row in response["items"]]
        expected_status = 201 if name == "putGlobalBulk" else 200
        if [item["_index"] for item in items] != ["tickets", "tickets-copy"] or any(
                item["status"] != expected_status or item["_id"] != "global" for item in items):
            raise AssertionError("Unexpected global bulk targets, order or status")
    if "Bulk" in name and response["errors"]:
        raise AssertionError(f"{name}: bulk example returned item errors")


def nested_examples(spec, port, tokens, compress):
    mapping = {"mappings":{"properties":{"variants":{"type":"nested","properties":{
        "color":{"type":"keyword"}, "size":{"type":"long"}}}}}}
    document = {"variants":[{"color":"black","size":42},{"color":"white","size":43}]}
    def send(method, path, body, schema, status, grant):
        Draft202012Validator({"components":spec["components"], "$ref":"#/components/schemas/"+schema}).validate(body)
        code, data = call(port, method, "/variants"+path, json.dumps(body).encode(),
                          "application/json", tokens[grant], compress)
        if code != status:
            raise AssertionError(f"Unexpected nested HTTP {code}")
        return json.loads(data)
    send("PUT", "", mapping, "CreateIndex", 200, "admin")
    send("PUT", "/_doc/a", document, "Document", 201, "admin")
    for size, expected in [(42,1),(43,0)]:
        clause = {"nested":{"path":"variants","score_mode":"none","query":{"bool":{"filter":[
            {"term":{"variants.color":"black"}},{"range":{"variants.size":{"gte":size}}}]}}}}
        for query in [clause, {"bool":{"filter":[clause]}}]:
            reply = send("POST", "/_count", {"query":query}, "CountRequest", 200, "admin")
            if reply["count"] != expected:
                raise AssertionError("Nested conditions matched different objects")


def vector_examples(spec, port, tokens, compress):
    def send(method, path, body, schema, status):
        Draft202012Validator({"components":spec["components"], "$ref":"#/components/schemas/"+schema}).validate(body)
        code, data = call(port, method, "/vectors"+path, json.dumps(body).encode(),
                          "application/json", tokens["admin"], compress)
        if code != status:
            raise AssertionError(f"Unexpected vector HTTP {code}")
        return json.loads(data)
    send("PUT", "", {"mappings":{"properties":{"point":{"type":"knn_vector","dimension":2},
         "group":{"type":"keyword"}}}}, "CreateIndex", 200)
    for key, group, point in [("a","east",[0,0]), ("b","west",[1,2])]:
        send("PUT", "/_doc/"+key, {"group":group,"point":point}, "Document", 201)
    for method in ["GET","POST"]:
        request = {"query":{"knn":{"point":{"vector":[0,0],"k":1,"filter":{"term":{"group":"west"}}}}}}
        response = send(method, "/_search", request, "KnnRequest", 200)
        Draft202012Validator({"components":spec["components"], "$ref":"#/components/schemas/SearchResponse"}).validate(response)
        if [item["_id"] for item in response["hits"]["hits"]] != ["b"]:
            raise AssertionError("Vector prefilter failed")
        fusion = {"query":{"rustsearch_rrf":{"text":{"group":"east"}, **request["query"]}}}
        reply = send(method, "/_search", fusion, "RrfRequest", 200)
        Draft202012Validator({"components":spec["components"], "$ref":"#/components/schemas/SearchResponse"}).validate(reply)
        if [item["_id"] for item in reply["hits"]["hits"]] != ["b"] or reply["hits"]["total"]["value"] != 1:
            raise AssertionError("Rank fusion must filter both branches")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, help="Local RustSearch CLI executable")
    parser.add_argument("--gzip", action="store_true", help="Compress request examples and accept gzip replies")
    args = parser.parse_args()
    spec = json.loads(SPEC.read_text(encoding="utf-8"))
    validate(spec)
    operations = {
        op["operationId"]: (path, method.upper(), op)
        for path, entry in spec["paths"].items()
        for method, op in entry.items() if method != "parameters"
    }
    missing = set(operations).symmetric_difference(ORDER)
    if missing or len(ORDER) != len(operations):
        raise AssertionError(f"Update the operation sequence: {sorted(missing)}")
    with local_server(args.binary.resolve(strict=True)) as (port, tokens):
        state = {}
        for name in ORDER:
            check_operation(spec, port, tokens, *operations[name], args.gzip, state)
        nested_examples(spec, port, tokens, args.gzip)
        vector_examples(spec, port, tokens, args.gzip)
    print(f"Validated OpenAPI and {len(ORDER)} operations, examples, grants and responses")


if __name__ == "__main__":
    main()
