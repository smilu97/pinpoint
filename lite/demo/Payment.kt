import jakarta.servlet.http.HttpServlet
import jakarta.servlet.http.HttpServletRequest
import jakarta.servlet.http.HttpServletResponse
import kotlin.random.Random

class Payment : HttpServlet() {
    override fun doGet(req: HttpServletRequest, res: HttpServletResponse) {
        val decline = req.getParameter("decline").toBoolean()
        Thread.sleep(if (decline) 350L else Random.nextLong(20, 95))
        if (decline) {
            res.sendError(503, "Simulated payment timeout")
            return
        }
        res.writer.print(req.getParameter("amount").toInt())
    }
}

fun main() = LocalServer.start(18106, "/charge", Payment())
