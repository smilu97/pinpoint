#!/bin/sh
set -eu
cd "$(dirname "$0")"
mkdir -p .runtime/classes
jar_path() {
  path="$1/$2/$3/$2-$3.jar"
  cached="$HOME/.m2/repository/$path"
  if [ -f "$cached" ]; then
    echo "$cached"
  else
    localjar=".runtime/$2-$3.jar"
    if [ ! -f "$localjar" ]; then
      curl -fsSL "https://repo.maven.apache.org/maven2/$path" -o "$localjar.tmp"
      mv "$localjar.tmp" "$localjar"
    fi
    echo "$localjar"
  fi
}
classpath=".runtime/classes"
for dep in 'org/apache/tomcat/embed tomcat-embed-core 10.1.44' 'jakarta/annotation jakarta.annotation-api 2.1.1' 'org/jetbrains/kotlin kotlin-stdlib 2.0.10'; do
  file=$(jar_path $dep)
  classpath="$classpath:$file"
done
compiler="$classpath"
for dep in 'org/jetbrains/kotlin kotlin-compiler 2.0.10' 'org/jetbrains/kotlin kotlin-script-runtime 2.0.10' 'org/jetbrains/kotlin kotlin-reflect 1.6.10' 'org/jetbrains/intellij/deps trove4j 1.0.20200330' 'org/jetbrains/kotlinx kotlinx-coroutines-core-jvm 1.5.0' 'org/jetbrains annotations 26.0.2'; do
  file=$(jar_path $dep)
  compiler="$compiler:$file"
done
javac -cp "$classpath" -d .runtime/classes Inventory.java
java -cp "$compiler" org.jetbrains.kotlin.cli.jvm.K2JVMCompiler -no-stdlib -no-reflect -cp "$classpath" -d .runtime/classes Payment.kt
echo "$classpath" > .runtime/classpath
if [ ! -f .runtime/pinpoint-agent-4.0.1/pinpoint-bootstrap.jar ]; then
  curl -fsSL https://github.com/pinpoint-apm/pinpoint/releases/download/v4.0.1/pinpoint-agent-4.0.1.tar.gz -o .runtime/agent.tar.gz
  tar -xzf .runtime/agent.tar.gz -C .runtime
fi
