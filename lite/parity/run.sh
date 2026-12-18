#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
: "${JAVA_8_HOME:?}" "${JAVA_11_HOME:?}" "${JAVA_17_HOME:?}"
./mvnw -B -ntp -T 3 -Dskip.installnodenpm -Dskip.yarn -Dskip.npm \
    -pl inspector-module/inspector-web,applicationmap,alarm/alarm-common,uristat/uristat-collector,web -am \
    -Dtest=SpanCallTreeAsyncSiblingChainTest,SpanAlignerTest,SpanCallTreeTest,TransactionCallTreeCallStackSerializerTest,TraceViewerDataTest,ApdexScoreControllerTest,TimeWindowSlotCentricSamplerTest,TimeWindowTest,HistogramTest,ApdexScoreTest,DeltaProcessorTest,AvgUsingIntervalPostProcessorTest,AgentStatusTimelineBuilderTest,WebhookAlarmSenderTest,AlarmMessageFormatterTest,GrpcSpanBinderTest,AlarmNotificationDispatcherTest \
    -Dsurefire.failIfNoSpecifiedTests=false -Dcheckstyle.skip=true test
python3 lite/parity/check.py
