import com.fasterxml.jackson.databind.ObjectMapper;
import com.fasterxml.jackson.databind.node.ObjectNode;
import com.navercorp.pinpoint.alarm.evaluation.MetricQueryResult;
import com.navercorp.pinpoint.alarm.sender.*;
import com.navercorp.pinpoint.alarm.service.AlarmDataSourceRegistry;
import com.navercorp.pinpoint.alarm.vo.*;
import com.navercorp.pinpoint.applicationmap.histogram.ApdexScore;
import com.navercorp.pinpoint.applicationmap.histogram.Histogram;
import com.navercorp.pinpoint.common.server.bo.*;
import com.navercorp.pinpoint.common.server.io.*;
import com.navercorp.pinpoint.common.server.uid.ServiceUid;
import com.navercorp.pinpoint.common.server.util.AgentEventType;
import com.navercorp.pinpoint.common.timeseries.time.Range;
import com.navercorp.pinpoint.common.trace.HistogramSchemas;
import com.navercorp.pinpoint.grpc.trace.*;
import com.navercorp.pinpoint.uristat.collector.model.UriStat;
import com.navercorp.pinpoint.web.trace.span.SpanChunkEventAlign;
import com.navercorp.pinpoint.web.vo.AgentEvent;
import com.navercorp.pinpoint.web.vo.timeline.inspector.AgentStatusTimelineBuilder;
import org.springframework.web.client.RestTemplate;
import org.thymeleaf.TemplateEngine;

import com.navercorp.pinpoint.web.query.controller.QueryController;
import com.navercorp.pinpoint.web.query.service.*;
import com.navercorp.pinpoint.web.servertime.controller.ServerTimeController;
import com.navercorp.pinpoint.web.authorization.controller.UserController;
import com.navercorp.pinpoint.user.service.UserService;
import org.springframework.boot.web.embedded.tomcat.TomcatServletWebServerFactory;
import org.springframework.boot.web.server.WebServer;
import org.springframework.web.context.support.GenericWebApplicationContext;
import org.springframework.web.servlet.DispatcherServlet;
import jakarta.servlet.ServletRegistration;
import java.io.File;
import java.net.*;
import java.net.http.*;
import static org.mockito.Mockito.mock;
import static org.mockito.Mockito.when;
import com.navercorp.pinpoint.web.trace.model.TraceViewerData;
import com.navercorp.pinpoint.web.trace.callstacks.Record;
import com.navercorp.pinpoint.web.trace.callstacks.RecordSet;
import java.util.List;
import java.util.ArrayList;
import com.navercorp.pinpoint.common.timeseries.window.TimeWindow;
import com.navercorp.pinpoint.common.timeseries.window.TimeWindowSlotCentricSampler;
import com.navercorp.pinpoint.inspector.web.model.InspectorMetricData;
import com.navercorp.pinpoint.inspector.web.model.InspectorMetricValue;
import com.navercorp.pinpoint.inspector.web.view.InspectorMetricView;
import com.navercorp.pinpoint.inspector.web.definition.metric.AvgUsingIntervalPostProcessor;

public class Reference {
    public static void main(String[] args) throws Exception {
        ObjectMapper mapper = new ObjectMapper();
        ObjectNode out = mapper.createObjectNode();
        Histogram histogram = new Histogram(HistogramSchemas.NORMAL_SCHEMA);
        int[] elapsed = {0, 999, 1000, 1001, 2999, 3000, 3001, 5000, 5001, 5500};
        for (int ms : elapsed) {
            histogram.addCallCountByElapsedTime(ms, ms == 5500);
        }
        out.putPOJO("elapsed", elapsed);
        out.putPOJO("histogram", histogram);
        out.putPOJO("apdex", ApdexScore.newApdexScore(histogram));
        out.put("average", histogram.getAvgElapsed());
        UriStat uri = new UriStat(200, "t", "shop", "Orders", "agent", "/checkout", 1200, 1500,
                List.of(2, 1, 0, 0, 1, 0, 0, 0), List.of(1, 0, 0, 0, 0, 0, 0, 0), 0);
        out.put("uriApdex", uri.getApdexRaw() / uri.getCount());
        out.put("uriFailures", uri.getFailureCount());

        List<AgentEvent> events = List.of(new AgentEvent("agent", 100, 100, AgentEventType.AGENT_CONNECTED),
                new AgentEvent("agent", 100, 350, AgentEventType.AGENT_SHUTDOWN));
        out.putPOJO("events", events);
        out.putPOJO("timeline", new AgentStatusTimelineBuilder(Range.between(50, 400), null, events).build().getTimelineSegments());

        DefaultServerHeader header = new DefaultServerHeader("agent", "agent", "Orders", "shop", () -> ServiceUid.DEFAULT, 100, 1001, false);
        GrpcSpanBinder binder = new GrpcSpanBinder();
        PTransactionId id = PTransactionId.newBuilder().setAgentId("agent").setAgentStartTime(100).setSequence(1).build();
        PSpan span = PSpan.newBuilder().setVersion(1).setTransactionId(id).setSpanId(1).setParentSpanId(-1)
                .setStartTime(100).setElapsed(3).addSpanEvent(PSpanEvent.newBuilder().setDepth(1)
                        .setStartElapsed(1).setEndElapsed(2).setAsyncEvent(7)).build();
        PSpanChunk chunk = PSpanChunk.newBuilder().setVersion(1).setTransactionId(id).setSpanId(1).setKeyTime(101)
                .setLocalAsyncId(PLocalAsyncId.newBuilder().setAsyncId(7).setSequence(1))
                .addSpanEvent(PSpanEvent.newBuilder().setDepth(1).setStartElapsed(8).setEndElapsed(4)).build();
        SpanBo parent = binder.bindSpanBo(span, header, 200);
        SpanChunkBo child = binder.bindSpanChunkBo(chunk, header, 200);
        SpanChunkEventAlign align = new SpanChunkEventAlign(parent, child, binder.bindSpanEventBoList(chunk.getSpanEventList()).get(0));
        out.put("asyncStart", align.getStartTimeNanos() / 1000000);
        out.put("asyncLink", align.getAsyncId() == binder.bindSpanEventBoList(span.getSpanEventList()).get(0).getNextAsyncId());
        RecordSet records = mock(RecordSet.class);
        when(records.getStartTime()).thenReturn(100L);
        when(records.getEndTime()).thenReturn(113L);
        when(records.getApplicationName()).thenReturn("agent");
        List<Record> rows = List.of(
                record(1, 0, 100, 3, ""), record(2, 1, 101, 2, ""),
                record(3, 2, align.getStartTimeNanos() / 1000000, 4, "ASYNC"));
        when(records.getRecordList()).thenReturn(rows);
        out.putPOJO("viewer", new TraceViewerData(records).getTraceEvents());
        out.put("span", span.toByteArray());
        out.put("chunk", chunk.toByteArray());
        AlarmRuleV2 rule = new AlarmRuleV2();
        rule.setApplicationName("Orders");
        rule.setSeverity(AlarmSeverity.CRITICAL);
        rule.setName("Errors");
        rule.setServiceName("shop");
        rule.setDataSource("APPLICATION_RESPONSE");
        AlarmMessageFormatter formatter = new AlarmMessageFormatter(new TemplateEngine(), "", null,
                "/config/alarm", new AlarmDataSourceRegistry(List.of()));
        String sms = formatter.formatTitle(rule, null, MetricQueryResult.empty()) + "\n"
                + formatter.formatSmsBody(rule, null, MetricQueryResult.empty());
        out.put("sms", sms.replaceFirst("[0-9]{4}-[0-9]{2}-[0-9]{2} [0-9:]+ .+$", "TIME"));
        WebhookAlarmSender sender = new WebhookAlarmSender(new RestTemplate(), formatter);
        AlarmNotificationChannel channel = new AlarmNotificationChannel();
        channel.setDestination("https://example.test");
        for (String format : List.of("DEFAULT", "SLACK")) {
            AlarmNotificationChannelConfig config = new AlarmNotificationChannelConfig(format, null, "${service_name} / ${application_name}");
            out.set(format, mapper.readTree(sender.prepare(rule, channel, config, MetricQueryResult.empty()).content()));
            AlarmNotificationChannelConfig defaults = new AlarmNotificationChannelConfig(format, null, null);
            ObjectNode standard = (ObjectNode) mapper.readTree(sender.prepare(rule, channel, defaults, MetricQueryResult.empty()).content());
            String key = format.equals("SLACK") ? "text" : "body";
            String text = standard.get(key).textValue();
            standard.put(key, text.replaceFirst("[0-9]{4}-[0-9]{2}-[0-9]{2} [0-9:]+ .+$", "TIME"));
            out.set("default" + format, standard);
        }
        List<InspectorMetricValue> counts = new ArrayList<>();
        for (String key : List.of("sampledNewCount", "sampledContinuationCount", "unsampledNewCount",
                "unsampledContinuationCount", "skippedNewSkipCount", "skippedContinuationCount", "collectInterval")) {
            double value = key.equals("collectInterval") ? 15000.0 : 5.0;
            counts.add(new InspectorMetricValue(key, List.of(), "spline", "count", List.of(value)));
        }
        List<InspectorMetricValue> series = new AvgUsingIntervalPostProcessor().postProcess(counts);
        TimeWindow window = new TimeWindow(Range.between(50, 400), new TimeWindowSlotCentricSampler(10000, 200));
        out.putPOJO("tps", new InspectorMetricView(new InspectorMetricData("Transactions Per Second", window.getTimeseriesWindows(), series)));
        out.putPOJO("slots", new TimeWindow(Range.between(50000, 14000000), new TimeWindowSlotCentricSampler(30000, 200)).getTimeseriesWindows());
        compareHttp(out, mapper);
        mapper.writeValue(new File(args[0]), out);
    }

    // Run the original controllers on loopback. User storage is mocked for input validation.
    private static Record record(int id, int parent, long begin, long elapsed, String type) {
        Record r = mock(Record.class);
        when(r.getId()).thenReturn(id);
        when(r.getParentId()).thenReturn(parent);
        when(r.getApplicationName()).thenReturn("agent");
        when(r.getApiType()).thenReturn(type);
        when(r.getTitle()).thenReturn("API-METADATA-NOT-FOUND");
        when(r.getBegin()).thenReturn(begin);
        when(r.getElapsed()).thenReturn(elapsed);
        return r;
    }

    private static void compareHttp(ObjectNode out, ObjectMapper mapper) throws Exception {
        TomcatServletWebServerFactory factory = new TomcatServletWebServerFactory(0);
        factory.setAddress(InetAddress.getByName("127.0.0.1"));
        WebServer server = factory.getWebServer(ctx -> {
            GenericWebApplicationContext spring = new GenericWebApplicationContext(ctx);
            QueryService[] queries = {new SqlQueryService(), new MongoQueryService()};
            spring.registerBean(QueryController.class, () -> new QueryController(new QueryServiceFactory(queries)));
            spring.registerBean(ServerTimeController.class);
            spring.registerBean(UserController.class, () -> new UserController(mock(UserService.class)));
            spring.registerBean(org.springframework.web.servlet.mvc.method.annotation.RequestMappingHandlerAdapter.class, () -> {
                org.springframework.web.servlet.mvc.method.annotation.RequestMappingHandlerAdapter adapter =
                        new org.springframework.web.servlet.mvc.method.annotation.RequestMappingHandlerAdapter();
                adapter.setMessageConverters(List.of(new org.springframework.http.converter.json.MappingJackson2HttpMessageConverter()));
                return adapter;
            });
            ServletRegistration.Dynamic registration = ctx.addServlet("pinpoint", new DispatcherServlet(spring));
            registration.addMapping("/");
            registration.setLoadOnStartup(1);
        });
        try {
            server.start();
            HttpClient client = HttpClient.newHttpClient();
            String base = "http://127.0.0.1:" + server.getPort();
            for (String[] test : List.of(
                    new String[]{"sql", "/api/bind", "type=sql&metaData=select+%3F&bind=42"},
                    new String[]{"mongo", "/api/bind", "type=mongoJson&metaData=%7B%22id%22%3A%22%3F%22%7D&bind=123"},
                    new String[]{"user", "/api/user", "{\"userId\":\"demo\",\"name\":\"tester\"}"},
                    new String[]{"badUser", "/api/user", "{\"userId\":\"x\",\"name\":\"tester\"}"})) {
                String type = test[1].endsWith("bind") ? "application/x-www-form-urlencoded" : "application/json";
                HttpRequest request = HttpRequest.newBuilder(URI.create(base + test[1])).header("Content-Type", type)
                        .POST(HttpRequest.BodyPublishers.ofString(test[2])).build();
                HttpResponse<String> response = client.send(request, HttpResponse.BodyHandlers.ofString());
                int expected = test[0].equals("badUser") ? 400 : 200;
                if (response.statusCode() != expected) {
                    throw new AssertionError(test[0] + " returned " + response.statusCode());
                }
                ObjectNode result = out.putObject(test[0]);
                result.put("url", test[1]).put("type", type).put("request", test[2]).put("status", expected);
                if (expected == 200) {
                    result.set("body", mapper.readTree(response.body()));
                }
            }
        } finally {
            server.stop();
            server.destroy();
        }
    }
}
