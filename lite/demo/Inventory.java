import jakarta.servlet.http.HttpServlet;
import jakarta.servlet.http.HttpServletRequest;
import jakarta.servlet.http.HttpServletResponse;
import org.apache.catalina.startup.Tomcat;
import java.io.IOException;
import java.util.concurrent.ThreadLocalRandom;

public class Inventory extends HttpServlet {
    @Override
    protected void doGet(HttpServletRequest req, HttpServletResponse res) throws IOException {
        int quantity = Integer.parseInt(req.getParameter("qty"));
        try {
            Thread.sleep(ThreadLocalRandom.current().nextInt(10, 45));
        } catch (InterruptedException interrupted) {
            Thread.currentThread().interrupt();
            res.sendError(503);
            return;
        }
        res.getWriter().print(100 - quantity);
    }

    public static void main(String[] args) throws Exception {
        LocalServer.start(18103, "/stock", new Inventory());
    }
}

class LocalServer {
    static void start(int port, String route, HttpServlet servlet) throws Exception {
        Tomcat server = new Tomcat();
        server.setBaseDir(".runtime/tomcat-" + port);
        server.setPort(port);
        server.getConnector().setProperty("address", "127.0.0.1");
        org.apache.catalina.Context context = server.addContext("", null);
        Tomcat.addServlet(context, "handler", servlet);
        context.addServletMappingDecoded(route, "handler");
        server.start();
        server.getServer().await();
    }
}
