import random
import time

from flask import Flask, request

app = Flask(__name__)


@app.get("/price")
def price():
    quantity = int(request.args["qty"])
    time.sleep(random.uniform(0.01, 0.06))
    return str(quantity * (9000 if quantity >= 3 else 10000))


app.run(host="127.0.0.1", port=18104, use_reloader=False)
