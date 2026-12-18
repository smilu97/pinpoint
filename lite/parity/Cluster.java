import com.navercorp.pinpoint.common.hbase.it.HbaseTestCluster;
import org.apache.hadoop.hbase.TableName;
import org.apache.hadoop.hbase.client.ColumnFamilyDescriptorBuilder;
import org.apache.hadoop.hbase.client.TableDescriptorBuilder;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.charset.StandardCharsets;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

class Cluster {
    public static void main(String[] args) throws Exception {
        Pattern create = Pattern.compile("create '([^']+)', +\\{ NAME => '([^']+)'");
        Pattern family = Pattern.compile("NAME => '([^']+)'");
        try (HbaseTestCluster cluster = new HbaseTestCluster()) {
            cluster.start();
            int tables = 0;
            for (String line : Files.readAllLines(Path.of(args[0]))) {
                Matcher m = create.matcher(line);
                if (m.find()) {
                    TableDescriptorBuilder table = TableDescriptorBuilder.newBuilder(TableName.valueOf(m.group(1)));
                    Matcher names = family.matcher(line);
                    while (names.find()) {
                        table.setColumnFamily(ColumnFamilyDescriptorBuilder.of(names.group(1).getBytes(StandardCharsets.UTF_8)));
                    }
                    cluster.createTable(table.build());
                    tables++;
                } else if (line.startsWith("create ")) {
                    throw new IllegalArgumentException(line);
                }
            }
            System.out.println("Tables " + tables);
            Files.writeString(Path.of("zk.port"), cluster.getConfiguration().get("hbase.zookeeper.property.clientPort"));
            while (!Files.exists(Path.of("stop"))) {
                Thread.sleep(1000);
            }
        }
    }
}
